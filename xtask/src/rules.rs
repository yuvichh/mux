//! The rules of this repository that no compiler or lint holds by itself,
//! as tests. Each was a sentence in a document once, and some of those
//! sentences were no longer true. Here a broken rule fails the build, on
//! every machine and for whoever wrote the change.

use super::{
    AENEAS_RELEASE, PROVEN_MODULES, deps, git, layers, output, third_party, workspace_root,
};
use std::collections::BTreeSet;

fn read(path: &str) -> String {
    let full = workspace_root().join(path);
    std::fs::read_to_string(&full).unwrap_or_else(|e| panic!("cannot read {}: {e}", full.display()))
}

/// The folders of `crates/`, each of which is a package of its own name.
fn crates() -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(workspace_root().join("crates"))
        .expect("crates/ is there")
        .map(|entry| {
            entry
                .expect("a folder")
                .file_name()
                .into_string()
                .expect("UTF-8")
        })
        .filter(|name| !name.starts_with('.'))
        .collect();
    names.sort();
    names
}

/// Every file git tracks, with its mode. None where this is not a checkout:
/// in a source archive there is nothing to ask.
fn tracked() -> Option<Vec<(String, String)>> {
    if !workspace_root().join(".git").exists() {
        return None;
    }
    let listing = output(git().args(["ls-files", "--stage"])).expect("git lists its files");
    Some(
        listing
            .lines()
            .map(|line| {
                // "<mode> <object> <stage>\t<path>"
                let (about, path) = line.split_once('\t').expect("a tab before the path");
                let mode = about.split(' ').next().expect("a mode");
                (mode.to_owned(), path.to_owned())
            })
            .collect(),
    )
}

/// A development task that needs logic is Rust, run with `cargo xtask`, and
/// a test is Rust, run by `cargo`. The one script is the installer, which
/// has to run on a machine that has nothing of mux yet.
#[test]
fn the_only_script_is_the_installer() {
    const ENDINGS: &[&str] = &[
        ".sh", ".bash", ".zsh", ".fish", ".py", ".rb", ".pl", ".ps1", ".bat", ".cmd", ".js",
        ".mjs", ".ts",
    ];
    let Some(tracked) = tracked() else { return };
    let scripts: Vec<&str> = tracked
        .iter()
        .filter(|(mode, path)| mode == "100755" || ENDINGS.iter().any(|end| path.ends_with(end)))
        .map(|(_, path)| path.as_str())
        .filter(|path| *path != "install.sh")
        .collect();
    assert!(
        scripts.is_empty(),
        "these are scripts, or files that can be run: {scripts:?}. Write the task in \
         xtask/src/main.rs, or the test in Rust"
    );
}

/// A library does not panic on bad input, and documents everything it
/// offers. Both are about a library's public surface, so each says so at
/// the top of its `lib.rs`, and a new library has to as well.
#[test]
fn every_library_refuses_to_panic_and_documents_what_it_offers() {
    for name in crates() {
        let path = format!("crates/{name}/src/lib.rs");
        if !workspace_root().join(&path).exists() {
            continue;
        }
        let dense: String = read(&path).split_whitespace().collect();
        for line in [
            "#![warn(missing_docs)]",
            "#![cfg_attr(not(test),deny(clippy::unwrap_used,clippy::expect_used,clippy::panic))]",
        ] {
            assert!(
                dense.contains(line),
                "{path} does not begin with `{line}`: copy the lines from crates/model/src/lib.rs"
            );
        }
    }
}

/// The lints are set once, in the workspace's `Cargo.toml`, and every
/// package takes them from there.
#[test]
fn every_package_takes_the_lints_of_the_workspace() {
    let mut manifests: Vec<String> = crates()
        .iter()
        .map(|name| format!("crates/{name}/Cargo.toml"))
        .collect();
    manifests.extend([
        "benches/Cargo.toml".to_owned(),
        "xtask/Cargo.toml".to_owned(),
    ]);
    for path in manifests {
        assert!(
            read(&path).contains("[lints]\nworkspace = true"),
            "{path} has no `[lints]` section with `workspace = true`"
        );
    }
}

/// Which of this workspace's crates each crate may be built on. `model`
/// holds the decisions and stands on nothing. A backend adapts one kind of
/// place to `model` and knows no other backend. `peer` alone also drives a
/// transfer and reads folders, and `cli` puts them together.
const BELOW: &[(&str, &[&str])] = &[
    ("model", &[]),
    ("engine", &["model"]),
    ("fs", &["model"]),
    ("web", &["model"]),
    ("ssh", &["model"]),
    ("crypt", &["model"]),
    // A store is spoken to over HTTP, with the client `web` makes, and a
    // file is made whole in a folder of this machine before it is sent. The
    // engine works out the digest a drive is to confirm.
    ("cloud", &["model", "engine", "fs", "web"]),
    ("peer", &["model", "engine", "fs"]),
    (
        "cli",
        &[
            "model", "engine", "fs", "web", "ssh", "crypt", "cloud", "peer",
        ],
    ),
];

#[test]
fn a_crate_is_built_only_on_the_crates_below_it() {
    for name in crates() {
        let Some((_, allowed)) = BELOW.iter().find(|(known, _)| *known == name) else {
            panic!(
                "crates/{name} is new: say in BELOW (xtask/src/rules.rs) what it may be built on"
            )
        };
        let tree = output(super::cargo().args([
            "tree",
            "--locked",
            "--all-features",
            "--edges",
            "normal",
            "--depth",
            "1",
            "--prefix",
            "none",
            "--package",
            &name,
        ]))
        .expect("cargo lists what the crate depends on");
        // The first line is the crate itself. Of the rest, this workspace's
        // own crates are the ones printed with the folder they live in.
        let unexpected: Vec<&str> = tree
            .lines()
            .skip(1)
            .filter(|line| third_party(line).is_none())
            .filter_map(|line| line.split_whitespace().next())
            .filter(|dependency| !allowed.contains(dependency))
            .collect();
        assert!(
            unexpected.is_empty(),
            "{name} depends on {unexpected:?}, and may be built only on {allowed:?}: see BELOW in \
             xtask/src/rules.rs"
        );
    }
}

#[test]
fn model_depends_on_nothing_that_reaches_a_disk_a_network_or_a_clock() {
    if let Err(why) = layers() {
        panic!("{why}");
    }
}

#[test]
fn the_list_of_shipped_crates_is_up_to_date() {
    if let Err(why) = deps(false) {
        panic!("{why}");
    }
}

/// What may not be written in a proven module, and why it is looked for.
const NOT_PLAIN: &[(&str, &str)] = &[
    (".iter()", "an iterator"),
    (".iter_mut()", "an iterator"),
    (".into_iter()", "an iterator"),
    (".map(", "an iterator adaptor"),
    (".filter(", "an iterator adaptor"),
    (".fold(", "an iterator adaptor"),
    (".collect(", "an iterator adaptor"),
    (".zip(", "an iterator adaptor"),
    (".enumerate(", "an iterator adaptor"),
    (".any(", "an iterator adaptor"),
    (".all(", "an iterator adaptor"),
    ("(|", "a closure"),
    (", |", "a closure"),
    ("= |", "a closure"),
    ("move |", "a closure"),
    ("String", "a string"),
    ("&str", "a string"),
    ("format!", "a string"),
    ("?", "the `?` operator"),
];

/// What one line of code holds that a proven module may not.
fn not_plain(line: &str) -> Vec<&'static str> {
    let code = line.split("//").next().unwrap_or_default();
    let mut found: Vec<&str> = NOT_PLAIN
        .iter()
        .filter(|(text, _)| code.contains(text))
        .map(|(_, what)| *what)
        .collect();
    if code.trim_start().starts_with("for ") {
        found.push("a `for` loop");
    }
    found
}

#[test]
fn what_is_not_plain_is_seen_and_what_is_plain_is_let_be() {
    for plain in [
        "    while at < bits.len() {",
        "        if a[at] != b[at] || at == 0 {",
        "        word |= 1 << (index % 64);",
        "            Kind::File | Kind::Link => true,",
        "    matches!(step, Step::Keep | Step::Copy)",
        "impl Default for Schedule {",
        "    let size = sizes.get(file).copied().unwrap_or(0);",
        "    // an iterator would do: .iter().map(|x| x + 1)",
        "const PART_SUFFIX: &[u8] = b\".mux-part\";",
    ] {
        assert!(
            not_plain(plain).is_empty(),
            "{plain:?} was taken for {:?}",
            not_plain(plain)
        );
    }
    for (line, what) in [
        ("    for index in 0..count {", "a `for` loop"),
        ("    let total: u64 = sizes.iter().sum();", "an iterator"),
        ("    sizes.sort_by(|a, b| a.cmp(b));", "a closure"),
        ("    let check = |x: u64| x > 0;", "a closure"),
        ("    spawn(move || run());", "a closure"),
        ("    let name = String::new();", "a string"),
        ("fn is_safe(name: &str) -> bool {", "a string"),
        (
            "    let size = sizes.get(file).copied()?;",
            "the `?` operator",
        ),
    ] {
        assert!(
            not_plain(line).contains(&what),
            "{line:?} was not seen to hold {what}"
        );
    }
}

/// The modules that are translated to Lean and proven are written plainly:
/// `while` loops and indexing, and no iterators, closures, strings or `?`.
/// That is what the translator accepts. `just proofs` finds out too, but it
/// needs Lean and runs on few machines, and this runs on all of them.
#[test]
fn proven_modules_are_written_plainly() {
    for module in PROVEN_MODULES {
        let path = format!(
            "crates/model/src/{}.rs",
            module.trim_start_matches("crate::").replace("::", "/")
        );
        let source = read(&path);
        // What is proven ends where the tests and the bounded proofs begin.
        let end = ["#[cfg(test)]", "#[cfg(kani)]"]
            .iter()
            .filter_map(|marker| source.find(marker))
            .min()
            .unwrap_or(source.len());
        for (number, line) in source[..end].lines().enumerate() {
            let found = not_plain(line);
            assert!(
                found.is_empty(),
                "{path}:{}: {} in a proven module. Write it with `while` and indexing, or move \
                 it out of the module: `just proofs` translates these to Lean",
                number + 1,
                found.join(" and ")
            );
        }
    }
}

/// The Lean code that is committed was made from the modules that are
/// listed, by the release of the translator that is named.
#[test]
fn the_committed_proofs_are_of_the_listed_modules() {
    let translated = read("proofs/Model/Funs.lean");
    for module in PROVEN_MODULES {
        let path = format!(
            "crates/model/src/{}.rs",
            module.trim_start_matches("crate::").replace("::", "/")
        );
        assert!(
            translated.contains(&path),
            "proofs/Model/Funs.lean has nothing from {path}: run `just proofs` and commit what \
             it writes"
        );
    }
    let revision = AENEAS_RELEASE.rsplit('-').next().expect("a revision");
    assert!(
        read("proofs/lakefile.toml").contains(&format!("rev = \"{revision}")),
        "proofs/lakefile.toml is not at the revision of AENEAS_RELEASE, {revision}"
    );
}

/// `just ci` runs on a contributor's machine what the workflow runs on
/// GitHub's: the two name the same jobs. `bench` needs Valgrind, which runs
/// on Linux only, so the workflow has it and the recipe does not.
#[test]
fn the_ci_recipe_and_the_workflow_run_the_same_jobs() {
    let workflow = read(".github/workflows/ci.yml");
    let jobs: BTreeSet<&str> = workflow
        .split_once("\njobs:\n")
        .expect("the workflow has jobs")
        .1
        .lines()
        .filter(|line| line.starts_with("  ") && !line.starts_with("   "))
        .filter_map(|line| line.trim().strip_suffix(':'))
        .collect();
    let justfile = read("justfile");
    let mut recipe: BTreeSet<&str> = justfile
        .lines()
        .find_map(|line| line.strip_prefix("ci:"))
        .expect("the justfile has a `ci` recipe")
        .split_whitespace()
        .collect();
    recipe.insert("bench");
    assert_eq!(
        jobs, recipe,
        "the jobs of .github/workflows/ci.yml and what `just ci` runs have come apart"
    );
}

/// What in the text of a commit names a tool as one who wrote it.
fn tool_marks(commit: &str) -> Vec<&'static str> {
    const MARKS: &[&str] = &[
        "co-authored-by: claude",
        "co-authored-by: cursor",
        "co-authored-by: copilot",
        "co-authored-by: codex",
        "co-authored-by: gemini",
        "co-authored-by: chatgpt",
        "co-authored-by: devin",
        "co-authored-by: aider",
        "noreply@anthropic.com",
        "cursoragent@cursor.com",
        "generated with [",
        "generated with claude",
        "generated by claude",
        "\u{1f916}",
    ];
    let lower = commit.to_lowercase();
    MARKS
        .iter()
        .copied()
        .filter(|mark| lower.contains(mark))
        .collect()
}

/// A commit is its author's alone: no tool is named as its author, its
/// committer or its co-author, and no line says what generated it. Looked
/// at are the commits that `origin/main` does not have yet, or the one
/// commit there is where the history was not fetched.
#[test]
fn no_commit_names_a_tool_as_its_author() {
    assert_eq!(
        tool_marks("fix: one slash\n\nCo-authored-by: Asha <asha@example.org>"),
        Vec::<&str>::new()
    );
    assert_eq!(
        tool_marks("fix: x\n\nCo-Authored-By: Claude <noreply@anthropic.com>").len(),
        2
    );
    assert_eq!(
        tool_marks("docs: y\n\nGenerated with [Some Tool](https://example.org)").len(),
        1
    );
    if tracked().is_none() {
        return;
    }
    let known = output(git().args(["rev-parse", "--verify", "--quiet", "origin/main"])).is_ok();
    let which = if known {
        "origin/main..HEAD"
    } else {
        "--max-count=1"
    };
    let commits = output(git().args(["log", "--format=%H%n%an <%ae>%n%cn <%ce>%n%B%x00", which]))
        .expect("git shows its commits");
    for commit in commits.split('\0').map(str::trim).filter(|c| !c.is_empty()) {
        let found = tool_marks(commit);
        assert!(
            found.is_empty(),
            "commit {} names a tool ({found:?}). Write the message again without it: \
             `git commit --amend`, or `git rebase -i origin/main` for an older one",
            commit.lines().next().unwrap_or_default()
        );
    }
}

/// The most bytes the root instructions may have. Eighteen runs of two
/// real tasks did as well with a kilobyte and a half of them as with a
/// hundred and twenty kilobytes of documents beside (issue #149), so the
/// file holds only what no check can tell, and a rule that a check can
/// hold is written here as a test.
const ROOT_BUDGET: usize = 2000;

/// What agents and people are told at the root is short, is in one file,
/// and names only what is there: a path that exists, a recipe the justfile
/// has, a crate of this workspace, or a name in this crate.
#[test]
fn the_root_instructions_are_short_and_name_only_what_is_there() {
    let root = read("AGENTS.md");
    assert!(
        root.len() <= ROOT_BUDGET,
        "AGENTS.md is {} bytes, over its budget of {ROOT_BUDGET}: if a check can hold the new \
         rule, write the check in xtask/src/rules.rs and leave the sentence out",
        root.len()
    );
    assert_eq!(
        read("CLAUDE.md").trim(),
        "@AGENTS.md",
        "CLAUDE.md only takes in AGENTS.md, so that there is one text"
    );

    let justfile = read("justfile");
    let recipes: BTreeSet<&str> = justfile
        .lines()
        .filter(|line| !line.starts_with([' ', '#', '\t']) && line.contains(':'))
        .filter_map(|line| line.split([' ', ':']).next())
        .collect();
    let own = read("xtask/src/main.rs");
    // Every second piece between backticks is something named.
    for named in root.split('`').skip(1).step_by(2) {
        let there = if let Some(names) = named.strip_prefix("just ") {
            names
                .split_whitespace()
                .all(|recipe| recipes.contains(recipe))
        } else if named.starts_with("--") {
            true
        } else if named.contains('/') || named.contains('.') {
            workspace_root().join(named).exists()
        } else {
            workspace_root().join("crates").join(named).is_dir() || own.contains(named)
        };
        assert!(
            there,
            "AGENTS.md names `{named}`, and there is no such path, recipe, crate or name"
        );
    }
}
