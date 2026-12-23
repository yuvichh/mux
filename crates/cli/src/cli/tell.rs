//! What a command says to a program: one JSON object on each line of
//! standard output, when it is run with `--json`.
//!
//! The shape of these lines is part of the tool's interface. Every line
//! carries `v`, the version of the shape, and `event`, which says what
//! kind of line it is. A field is added without changing `v`. Taking one
//! away, or changing what one means, changes it. docs/commands.md describes
//! each line.

use mux::place::Failure;
use serde::Serialize;
use std::io::Write;

/// The version of the shape of the lines.
const VERSION: u8 = 1;

/// One line.
#[derive(Debug, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub(super) enum Line<'a> {
    /// One excluded file or entire excluded directory.
    Excluded {
        place: &'a str,
        path: &'a str,
    },
    /// A copy begins, and this is what there is to copy.
    Start {
        source: &'a str,
        destination: &'a str,
        bytes: u64,
        files: u64,
    },
    /// So many of the bytes are at the destination.
    Progress {
        bytes: u64,
        of: u64,
    },
    /// A file is whole and has its final name.
    File {
        path: &'a str,
    },
    /// A copy is finished.
    Done {
        path: &'a str,
        bytes: u64,
        checked: &'a str,
        fetched: u64,
        kept: u64,
        #[serde(skip_serializing_if = "Option::is_none")]
        skipped_links: Option<usize>,
        #[serde(skip_serializing_if = "Option::is_none")]
        skipped_owners: Option<usize>,
        #[serde(skip_serializing_if = "Option::is_none")]
        skipped_acls: Option<usize>,
    },
    /// What a copy would do, from a dry run.
    Plan {
        source: &'a str,
        destination: &'a str,
        path: &'a str,
        bytes: u64,
        files: u64,
        checked: &'a str,
    },
    /// What is at a place.
    Probe {
        place: &'a str,
        name: &'a str,
        kind: &'a str,
        bytes: u64,
        files: u64,
        #[serde(skip_serializing_if = "Option::is_none")]
        hard_links: Option<usize>,
        #[serde(skip_serializing_if = "Option::is_none")]
        xattrs: Option<usize>,
        #[serde(skip_serializing_if = "Option::is_none")]
        owners: Option<usize>,
        #[serde(skip_serializing_if = "Option::is_none")]
        acls: Option<usize>,
        checked: &'a str,
        parts: bool,
        digests: Vec<Digest>,
        /// For a ticket: whether the machines that fetch it fetch from each
        /// other too.
        #[serde(skip_serializing_if = "Option::is_none")]
        swarm: Option<bool>,
        /// For a ticket: each machine it names, and how much it holds.
        #[serde(skip_serializing_if = "Option::is_none")]
        holders: Option<Vec<Holder>>,
        /// For a ticket: each web address it names, and why nothing would
        /// be fetched from it, if nothing would.
        #[serde(skip_serializing_if = "Option::is_none")]
        origins: Option<Vec<Origin>>,
    },
    /// Something is offered to other machines, and this is its ticket.
    Offer {
        ticket: &'a str,
        /// The four words that stand for the offer, if it has them.
        #[serde(skip_serializing_if = "Option::is_none")]
        code: Option<&'a str>,
        name: &'a str,
        bytes: u64,
        files: u64,
    },
    /// What was offered to one machine has arrived there whole, and the
    /// command ends.
    Sent {
        bytes: u64,
        machines: u64,
    },
    /// One thing a sync does, or with a dry run, would do.
    Step {
        step: &'a str,
        path: &'a str,
        /// The path that a file is moved from.
        #[serde(skip_serializing_if = "Option::is_none")]
        from: Option<&'a str>,
    },
    /// Everything a sync did, after its steps.
    Synced {
        source: &'a str,
        destination: &'a str,
        add: usize,
        replace: usize,
        #[serde(rename = "move")]
        moved: usize,
        touch: usize,
        remove: usize,
        keep: usize,
        blocked: usize,
        bytes: u64,
        fetched: u64,
        kept: u64,
        trash: Option<&'a str>,
        #[serde(skip_serializing_if = "Option::is_none")]
        skipped_owners: Option<usize>,
        #[serde(skip_serializing_if = "Option::is_none")]
        skipped_acls: Option<usize>,
    },
    /// Everything a sync would do, from a dry run, after its steps.
    SyncPlan {
        source: &'a str,
        destination: &'a str,
        add: usize,
        replace: usize,
        #[serde(rename = "move")]
        moved: usize,
        touch: usize,
        remove: usize,
        keep: usize,
        blocked: usize,
        bytes: u64,
        stopped: Option<String>,
    },
    Entry {
        path: &'a str,
        kind: &'a str,
        bytes: u64,
    },
    Size {
        place: &'a str,
        bytes: u64,
        files: u64,
        folders: u64,
        links: u64,
    },
    Room {
        place: &'a str,
        total: Option<u64>,
        used: Option<u64>,
        free: Option<u64>,
    },
    #[cfg_attr(
        not(feature = "cloud"),
        allow(dead_code, reason = "this build has no store to give a link to")
    )]
    Link {
        place: &'a str,
        url: &'a str,
        until: Option<&'a str>,
    },
    #[cfg_attr(
        not(feature = "cloud"),
        allow(dead_code, reason = "this build has no store to give a link to")
    )]
    Unlinked {
        place: &'a str,
    },
    Created {
        place: &'a str,
    },
    Touched {
        place: &'a str,
    },
    Removed {
        path: &'a str,
        dry_run: bool,
    },
    Moved {
        source: &'a str,
        destination: &'a str,
        dry_run: bool,
    },
    Data {
        base64: &'a str,
    },
    Hash {
        path: &'a str,
        digest: &'a str,
    },
    Comparison {
        path: &'a str,
        equal: bool,
    },
    #[cfg_attr(
        not(any(target_os = "linux", target_os = "macos")),
        allow(dead_code, reason = "this system cannot mount")
    )]
    Mounted {
        place: &'a str,
        path: &'a str,
        read_only: bool,
        allow_other: bool,
    },
    /// `mux serve` answers from now on.
    #[cfg_attr(
        not(feature = "web"),
        allow(dead_code, reason = "this build has no HTTP")
    )]
    Serving {
        place: &'a str,
        url: &'a str,
        /// A name and a password are asked for.
        login: bool,
        /// Other machines may reach it.
        open: bool,
        /// Whoever may read it may also change it.
        write: bool,
    },
    Protocol {
        scheme: &'a str,
        reads: bool,
        writes: bool,
        about: &'a str,
    },
    Id {
        node: &'a str,
    },
    /// A drive waits for its owner to open this page.
    #[cfg_attr(
        not(feature = "cloud"),
        allow(dead_code, reason = "this build has no drive to sign in to")
    )]
    SignIn {
        drive: &'a str,
        page: &'a str,
    },
    #[cfg_attr(
        not(feature = "cloud"),
        allow(dead_code, reason = "this build has no drive to sign in to")
    )]
    SignedIn {
        drive: &'a str,
    },
    /// Forgotten here, and `everywhere` if the drive took it back too.
    #[cfg_attr(
        not(feature = "cloud"),
        allow(dead_code, reason = "this build has no drive to sign in to")
    )]
    SignedOut {
        drive: &'a str,
        everywhere: bool,
    },
    /// The command failed. This is its last line.
    Error {
        code: u8,
        kind: &'a str,
        message: &'a str,
        hint: Option<&'a str>,
    },
}

/// The digest known of one file.
#[derive(Debug, Serialize)]
pub(super) struct Digest {
    /// The file's path under the place, with `/` between its parts. Empty
    /// if the place is the file.
    pub path: String,
    /// The digest, as `--hash` takes it.
    pub digest: String,
}

/// One machine a ticket names.
#[derive(Debug, Serialize)]
pub(super) struct Holder {
    /// Its node id.
    pub node: String,
    /// How many bytes it holds of what the ticket names, or nothing if it
    /// could not be asked.
    pub bytes: Option<u64>,
}

/// One web address a ticket names.
#[derive(Debug, Serialize)]
pub(super) struct Origin {
    pub address: String,
    /// Why nothing would be fetched from it, or nothing if it would be
    /// fetched from.
    pub unused: Option<String>,
}

/// A line with the version of its shape in front.
#[derive(Serialize)]
struct Versioned<'a> {
    v: u8,
    #[serde(flatten)]
    line: &'a Line<'a>,
}

/// The line as it is written.
pub(super) fn json(line: &Line<'_>) -> String {
    let line = Versioned { v: VERSION, line };
    // Every field is a number, a string, or a list of them, which cannot
    // fail to be written.
    serde_json::to_string(&line).unwrap_or_default()
}

pub(super) fn output_error(error: &std::io::Error) -> Failure {
    Failure::Fatal(format!(
        "Cannot write to standard output. Check the pipe or output file. {error}"
    ))
}

/// Write one result in the requested format, propagating a closed pipe.
pub(super) fn report(
    json: bool,
    line: &Line<'_>,
    text: std::fmt::Arguments<'_>,
) -> Result<(), Failure> {
    let mut out = std::io::stdout().lock();
    if json {
        write(&mut out, line)
    } else {
        writeln!(out, "{text}")
    }
    .map_err(|e| output_error(&e))
}

/// A fallible write for commands that stream to another program.
pub(super) fn write(output: &mut impl Write, line: &Line<'_>) -> std::io::Result<()> {
    writeln!(output, "{}", json(line))
}

/// Writes the line to standard output.
pub(super) fn say(line: &Line<'_>) {
    println!("{}", json(line));
}

#[cfg(test)]
mod tests {
    use super::super::page::{self, Page};
    use super::*;
    use serde_json::Value;
    use std::collections::{BTreeMap, BTreeSet};

    /// The fields of a JSON object, in the order they are written.
    struct Fields(Vec<(String, Value)>);

    impl<'de> serde::Deserialize<'de> for Fields {
        fn deserialize<D: serde::Deserializer<'de>>(from: D) -> Result<Self, D::Error> {
            struct InOrder;
            impl<'de> serde::de::Visitor<'de> for InOrder {
                type Value = Fields;

                fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    f.write_str("a JSON object")
                }

                fn visit_map<A: serde::de::MapAccess<'de>>(
                    self,
                    mut map: A,
                ) -> Result<Fields, A::Error> {
                    let mut fields = Vec::new();
                    while let Some(field) = map.next_entry()? {
                        fields.push(field);
                    }
                    Ok(Fields(fields))
                }
            }
            from.deserialize_map(InOrder)
        }
    }

    /// What is at a place, as a line: at a ticket, with what is only said
    /// of one, or at any other place, without it.
    fn probe(ticket: bool) -> Line<'static> {
        Line::Probe {
            place: "./a",
            name: "a",
            kind: "file",
            bytes: 5,
            files: 1,
            hard_links: ticket.then_some(1),
            xattrs: ticket.then_some(2),
            owners: ticket.then_some(1),
            acls: ticket.then_some(1),
            checked: "verified",
            parts: true,
            digests: vec![Digest {
                path: String::new(),
                digest: "sha256:00".into(),
            }],
            swarm: ticket.then_some(false),
            holders: ticket.then(|| {
                vec![Holder {
                    node: "bb".into(),
                    bytes: Some(5),
                }]
            }),
            origins: ticket.then(|| {
                vec![Origin {
                    address: "https://example.org/a".into(),
                    unused: None,
                }]
            }),
        }
    }

    /// Every line there is. A line that leaves fields out when there is
    /// nothing to say in them is here twice: without them, and then with
    /// them.
    fn every() -> Vec<Line<'static>> {
        let offer = |code| Line::Offer {
            ticket: "mux://aa?peer=bb",
            code,
            name: "a",
            bytes: 5,
            files: 1,
        };
        let (source, destination, path) = ("./a", "./b", "./b/a");
        let (add, replace, moved, touch) = (1, 2, 3, 4);
        let (remove, keep, blocked) = (5, 6, 7);
        let synced = |skipped_owners| Line::Synced {
            source,
            destination,
            add,
            replace,
            moved,
            touch,
            remove,
            keep,
            blocked,
            bytes: 7,
            fetched: 4,
            kept: 3,
            trash: Some("./b/.mux-trash/1"),
            skipped_owners,
            skipped_acls: skipped_owners,
        };
        let mut lines = vec![
            Line::Start {
                source,
                destination,
                bytes: 5,
                files: 1,
            },
            Line::Progress { bytes: 3, of: 5 },
            Line::File { path },
            Line::Done {
                path,
                bytes: 5,
                checked: "verified",
                fetched: 2,
                kept: 3,
                skipped_links: None,
                skipped_owners: None,
                skipped_acls: None,
            },
            Line::Done {
                path,
                bytes: 5,
                checked: "verified",
                fetched: 2,
                kept: 3,
                skipped_links: Some(1),
                skipped_owners: Some(1),
                skipped_acls: Some(1),
            },
            Line::Plan {
                source,
                destination,
                path,
                bytes: 5,
                files: 1,
                checked: "consistent",
            },
            probe(false),
            probe(true),
            offer(None),
            offer(Some("harbor-velvet-piano-sunset")),
            Line::Sent {
                bytes: 5,
                machines: 1,
            },
            Line::Step {
                step: "replace",
                path,
                from: None,
            },
            Line::Step {
                step: "move",
                path,
                from: Some(path),
            },
            synced(None),
            synced(Some(1)),
            Line::SyncPlan {
                source,
                destination,
                add,
                replace,
                moved,
                touch,
                remove,
                keep,
                blocked,
                bytes: 7,
                stopped: None,
            },
        ];
        lines.extend(inspection(source, path));
        lines
    }

    fn inspection(source: &'static str, path: &'static str) -> [Line<'static>; 21] {
        [
            Line::Entry {
                path,
                kind: "file",
                bytes: 7,
            },
            Line::Size {
                place: source,
                bytes: 7,
                files: 1,
                folders: 0,
                links: 0,
            },
            Line::Created { place: source },
            Line::Touched { place: source },
            Line::Removed {
                path,
                dry_run: false,
            },
            Line::Moved {
                source,
                destination: path,
                dry_run: false,
            },
            Line::Data { base64: "YQ==" },
            Line::Hash {
                path,
                digest: "sha256:00",
            },
            Line::Comparison { path, equal: true },
            Line::Mounted {
                place: source,
                path,
                read_only: true,
                allow_other: false,
            },
            Line::Protocol {
                scheme: "file",
                reads: true,
                writes: true,
                about: "local file",
            },
            Line::Id { node: "node" },
            Line::SignIn {
                drive: "gdrive",
                page: "https://example.org",
            },
            Line::SignedIn { drive: "gdrive" },
            Line::SignedOut {
                drive: "gdrive",
                everywhere: true,
            },
            Line::Error {
                code: 4,
                kind: "unreachable",
                message: "it said no",
                hint: Some("run it again"),
            },
            Line::Excluded {
                place: source,
                path,
            },
            Line::Serving {
                place: source,
                url: "http://127.0.0.1:8080/",
                login: false,
                open: false,
                write: false,
            },
            Line::Room {
                place: source,
                total: Some(10),
                used: Some(7),
                free: None,
            },
            Line::Link {
                place: source,
                url: "https://example.org/a",
                until: Some("2026-12-24T00:00:00Z"),
            },
            Line::Unlinked { place: source },
        ]
    }

    /// Where a line is among the kinds of line. A kind that is added
    /// does not build here until it is given a place, and the test below
    /// then asks for it in [`every`].
    fn place(line: &Line<'_>) -> usize {
        match line {
            Line::Start { .. } => 0,
            Line::Progress { .. } => 1,
            Line::File { .. } => 2,
            Line::Done { .. } => 3,
            Line::Plan { .. } => 4,
            Line::Probe { .. } => 5,
            Line::Offer { .. } => 6,
            Line::Sent { .. } => 7,
            Line::Step { .. } => 8,
            Line::Synced { .. } => 9,
            Line::SyncPlan { .. } => 10,
            Line::Entry { .. } => 11,
            Line::Size { .. } => 12,
            Line::Created { .. } => 13,
            Line::Touched { .. } => 14,
            Line::Removed { .. } => 15,
            Line::Moved { .. } => 16,
            Line::Data { .. } => 17,
            Line::Hash { .. } => 18,
            Line::Comparison { .. } => 19,
            Line::Mounted { .. } => 20,
            Line::Protocol { .. } => 21,
            Line::Id { .. } => 22,
            Line::Error { .. } => 26,
            Line::Excluded { .. } => 27,
            Line::Serving { .. } => 28,
            Line::Room { .. } => 29,
            Line::Link { .. } => 30,
            Line::Unlinked { .. } => 31,
            Line::SignIn { .. } => 23,
            Line::SignedIn { .. } => 24,
            Line::SignedOut { .. } => 25,
        }
    }

    /// What a kind of line is written with.
    #[derive(Default)]
    struct Shape {
        /// Every field it can have, in the order they are written.
        fields: Vec<(String, Value)>,
        /// The fields it always has.
        always: BTreeSet<String>,
        /// The fields of what its lists hold.
        inside: BTreeSet<String>,
    }

    /// The fields of every object inside `value`.
    fn inside(value: &Value, found: &mut BTreeSet<String>) {
        match value {
            Value::Array(values) => values.iter().for_each(|value| inside(value, found)),
            Value::Object(fields) => {
                for (name, value) in fields {
                    found.insert(name.clone());
                    inside(value, found);
                }
            }
            _ => {}
        }
    }

    /// The shape of each kind of line, by the word in its `event`, as the
    /// code writes the lines of [`every`].
    fn shapes() -> BTreeMap<String, Shape> {
        let mut shapes: BTreeMap<String, Shape> = BTreeMap::new();
        let mut places = Vec::new();
        for line in every() {
            places.push(place(&line));
            let Fields(fields) = serde_json::from_str(&json(&line)).unwrap();
            let event = fields[1].1.as_str().unwrap().to_owned();
            let names: BTreeSet<String> = fields.iter().map(|(name, _)| name.clone()).collect();
            let shape = shapes.entry(event).or_default();
            shape.always = if shape.fields.is_empty() {
                names
            } else {
                &shape.always & &names
            };
            for (_, value) in &fields {
                inside(value, &mut shape.inside);
            }
            // The fuller of the two is the one that comes later.
            shape.fields = fields;
        }
        places.dedup();
        assert_eq!(
            places,
            (0..=31).collect::<Vec<_>>(),
            "a line is not in `every`"
        );
        shapes
    }

    /// What kind of value a field has, as a person would say it.
    fn kind(value: &Value) -> &'static str {
        match value {
            Value::Null => "nothing",
            Value::Bool(_) => "true or false",
            Value::Number(_) => "a number",
            Value::String(_) => "a string",
            Value::Array(_) => "a list",
            Value::Object(_) => "an object",
        }
    }

    /// The table of lines in the command reference has a row for every
    /// kind of line that is written, and for no other.
    #[test]
    fn the_reference_has_a_row_for_every_line_and_no_other() {
        let page = Page::read(page::COMMANDS);
        let rows = page.table("`event`");
        let shapes = shapes();
        let listed: BTreeSet<&str> = rows
            .iter()
            .flat_map(|row| page::ticked(&row.cells[0]))
            .collect();
        let written: BTreeSet<&str> = shapes.keys().map(String::as_str).collect();
        assert_eq!(
            listed,
            written,
            "{}: the table of lines has rows for the first of these, and the code writes the \
             second",
            page.at(rows[0].line)
        );
    }

    /// Each row of that table names every field its line has, and none
    /// that it has not.
    #[test]
    fn a_row_of_the_reference_names_the_fields_of_its_line_and_no_other() {
        let page = Page::read(page::COMMANDS);
        let shapes = shapes();
        let mut wrong = Vec::new();
        for row in page.table("`event`") {
            let event = page::ticked(&row.cells[0])[0];
            let Some(shape) = shapes.get(event) else {
                continue;
            };
            let named = page::ticked(&row.cells[2]);
            let has: Vec<&str> = shape.fields.iter().map(|(name, _)| name.as_str()).collect();
            // Every line has the first two, and the page says so above
            // the table.
            for field in &has[2..] {
                if !named.contains(field) {
                    wrong.push(format!(
                        "{}: the row for `{event}` does not name `{field}`, and the line is \
                         written with {has:?}",
                        page.at(row.line)
                    ));
                }
            }
            for name in named {
                // A flag, or the word for nothing, is not a field.
                let field = !name.starts_with("--") && name != "null";
                if field && !has.contains(&name) && !shape.inside.contains(name) {
                    wrong.push(format!(
                        "{}: the row for `{event}` names `{name}`, and the line is written with \
                         {has:?}, and in its lists {:?}",
                        page.at(row.line),
                        shape.inside
                    ));
                }
            }
        }
        assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
    }

    /// The lines the reference shows as an example are lines as the code
    /// writes them: the same fields, in the same order, holding the same
    /// kinds of value.
    #[test]
    fn the_lines_the_reference_shows_are_written_so() {
        let page = Page::read(page::COMMANDS);
        let version = format!("which is {VERSION}, and `event`");
        assert!(
            page.says(&version),
            "{} does not say of `v`: {version}",
            page.path
        );
        let shapes = shapes();
        let blocks = page.block_lines();
        let shown: Vec<_> = blocks
            .iter()
            .filter(|code| code.text.starts_with('{'))
            .collect();
        assert!(shown.len() >= 4, "{} shows no lines", page.path);
        for code in shown {
            let at = page.at(code.line);
            let Fields(fields) = serde_json::from_str(&code.text)
                .unwrap_or_else(|error| panic!("{at}: the line is not JSON: {error}"));
            let names: Vec<&str> = fields.iter().map(|(name, _)| name.as_str()).collect();
            assert_eq!(names[..2], ["v", "event"], "{at}: a line begins with these");
            assert_eq!(
                fields[0].1, VERSION,
                "{at}: `v` is the version of the lines"
            );
            let event = fields[1].1.as_str().unwrap_or_default();
            let shape = shapes
                .get(event)
                .unwrap_or_else(|| panic!("{at}: the code writes no line with event `{event}`"));
            // As the code writes it, with the fields that may be left
            // out where the page leaves them out.
            let written: Vec<&str> = shape
                .fields
                .iter()
                .map(|(name, _)| name.as_str())
                .filter(|name| shape.always.contains(*name) || names.contains(name))
                .collect();
            assert_eq!(
                names, written,
                "{at}: the `{event}` line is shown with the first of these fields, and the code \
                 writes the second"
            );
            for (name, shown) in &fields {
                let written = shape.fields.iter().find(|(field, _)| field == name);
                let (shown, written) = (kind(shown), written.map_or("nothing", |w| kind(&w.1)));
                assert!(
                    shown == written || shown == "nothing" || written == "nothing",
                    "{at}: `{name}` of the `{event}` line is shown as {shown}, and the code \
                     writes {written}"
                );
            }
        }
    }

    /// The shape of every line, as a program that reads them relies on it.
    #[test]
    fn the_lines_are_written_as_documented() {
        let lines = [
            (
                Line::Start {
                    source: "https://example.org/a.bin",
                    destination: "./out/",
                    bytes: 5,
                    files: 1,
                },
                r#"{"v":1,"event":"start","source":"https://example.org/a.bin","destination":"./out/","bytes":5,"files":1}"#,
            ),
            (
                Line::Progress { bytes: 3, of: 5 },
                r#"{"v":1,"event":"progress","bytes":3,"of":5}"#,
            ),
            (
                Line::File { path: "out/a.bin" },
                r#"{"v":1,"event":"file","path":"out/a.bin"}"#,
            ),
            (
                Line::Done {
                    path: "out/a.bin",
                    bytes: 5,
                    checked: "verified",
                    fetched: 2,
                    kept: 3,
                    skipped_links: None,
                    skipped_owners: None,
                    skipped_acls: None,
                },
                r#"{"v":1,"event":"done","path":"out/a.bin","bytes":5,"checked":"verified","fetched":2,"kept":3}"#,
            ),
        ];
        for (line, written) in lines {
            assert_eq!(json(&line), written);
        }
    }

    /// The same, for the lines that are not about a copy.
    #[test]
    fn the_other_lines_are_written_as_documented() {
        let lines = [
            (
                Line::Plan {
                    source: "./a",
                    destination: "./out/",
                    path: "./out/a",
                    bytes: 5,
                    files: 2,
                    checked: "consistent",
                },
                r#"{"v":1,"event":"plan","source":"./a","destination":"./out/","path":"./out/a","bytes":5,"files":2,"checked":"consistent"}"#,
            ),
            (
                Line::Probe {
                    place: "./a",
                    name: "a",
                    kind: "folder",
                    bytes: 5,
                    files: 2,
                    hard_links: None,
                    xattrs: None,
                    owners: None,
                    acls: None,
                    checked: "consistent",
                    parts: true,
                    digests: vec![Digest {
                        path: "sub/b".into(),
                        digest: "sha256:00".into(),
                    }],
                    swarm: None,
                    holders: None,
                    origins: None,
                },
                r#"{"v":1,"event":"probe","place":"./a","name":"a","kind":"folder","bytes":5,"files":2,"checked":"consistent","parts":true,"digests":[{"path":"sub/b","digest":"sha256:00"}]}"#,
            ),
            (
                Line::Step {
                    step: "replace",
                    path: "sub/b",
                    from: None,
                },
                r#"{"v":1,"event":"step","step":"replace","path":"sub/b"}"#,
            ),
            (
                Line::Step {
                    step: "move",
                    path: "sub/b",
                    from: Some("b"),
                },
                r#"{"v":1,"event":"step","step":"move","path":"sub/b","from":"b"}"#,
            ),
            (
                Line::SyncPlan {
                    source: "./a",
                    destination: "./b",
                    add: 1,
                    replace: 2,
                    moved: 8,
                    touch: 3,
                    remove: 4,
                    keep: 5,
                    blocked: 6,
                    bytes: 7,
                    stopped: None,
                },
                r#"{"v":1,"event":"sync_plan","source":"./a","destination":"./b","add":1,"replace":2,"move":8,"touch":3,"remove":4,"keep":5,"blocked":6,"bytes":7,"stopped":null}"#,
            ),
            (
                Line::Synced {
                    source: "./a",
                    destination: "./b",
                    add: 1,
                    replace: 2,
                    moved: 8,
                    touch: 3,
                    remove: 4,
                    keep: 5,
                    blocked: 6,
                    bytes: 7,
                    fetched: 4,
                    kept: 3,
                    trash: Some("./b/.mux-trash/1.000000002"),
                    skipped_owners: None,
                    skipped_acls: None,
                },
                r#"{"v":1,"event":"synced","source":"./a","destination":"./b","add":1,"replace":2,"move":8,"touch":3,"remove":4,"keep":5,"blocked":6,"bytes":7,"fetched":4,"kept":3,"trash":"./b/.mux-trash/1.000000002"}"#,
            ),
            (
                Line::Error {
                    code: 4,
                    kind: "unreachable",
                    message: "it said \"no\"\n",
                    hint: None,
                },
                r#"{"v":1,"event":"error","code":4,"kind":"unreachable","message":"it said \"no\"\n","hint":null}"#,
            ),
        ];
        for (line, written) in lines {
            assert_eq!(json(&line), written);
        }
    }

    /// The same, for the lines that have to do with other machines.
    #[test]
    fn the_lines_about_other_machines_are_written_as_documented() {
        let lines = [
            (
                Line::Probe {
                    place: "mux://aa?peer=bb",
                    name: "a",
                    kind: "file",
                    bytes: 5,
                    files: 1,
                    hard_links: None,
                    xattrs: None,
                    owners: None,
                    acls: None,
                    checked: "verified",
                    parts: true,
                    digests: Vec::new(),
                    swarm: Some(false),
                    holders: Some(vec![
                        Holder {
                            node: "bb".into(),
                            bytes: Some(5),
                        },
                        Holder {
                            node: "cc".into(),
                            bytes: None,
                        },
                    ]),
                    origins: Some(vec![
                        Origin {
                            address: "https://example.org/a".into(),
                            unused: None,
                        },
                        Origin {
                            address: "https://example.net/a".into(),
                            unused: Some("it holds 4 bytes".into()),
                        },
                    ]),
                },
                r#"{"v":1,"event":"probe","place":"mux://aa?peer=bb","name":"a","kind":"file","bytes":5,"files":1,"checked":"verified","parts":true,"digests":[],"swarm":false,"holders":[{"node":"bb","bytes":5},{"node":"cc","bytes":null}],"origins":[{"address":"https://example.org/a","unused":null},{"address":"https://example.net/a","unused":"it holds 4 bytes"}]}"#,
            ),
            (
                Line::Offer {
                    ticket: "mux://aa?peer=bb",
                    code: None,
                    name: "a",
                    bytes: 5,
                    files: 2,
                },
                r#"{"v":1,"event":"offer","ticket":"mux://aa?peer=bb","name":"a","bytes":5,"files":2}"#,
            ),
            (
                Line::Offer {
                    ticket: "mux://aa?peer=bb",
                    code: Some("harbor-velvet-piano-sunset"),
                    name: "a",
                    bytes: 5,
                    files: 2,
                },
                r#"{"v":1,"event":"offer","ticket":"mux://aa?peer=bb","code":"harbor-velvet-piano-sunset","name":"a","bytes":5,"files":2}"#,
            ),
            (
                Line::Sent {
                    bytes: 5,
                    machines: 1,
                },
                r#"{"v":1,"event":"sent","bytes":5,"machines":1}"#,
            ),
        ];
        for (line, written) in lines {
            assert_eq!(json(&line), written);
        }
    }
}
