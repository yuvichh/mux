//! Collect three repeatable flags in command-line order. Expand a file
//! at its position before opening any source, destination or peer node.
use super::exit::Misuse;
use super::tell::{self, Line};
use clap::{Arg, ArgAction, ArgMatches, Command, FromArgMatches};
use mux::filter::{Action, Pattern, Rules};
use std::collections::BTreeSet;

#[derive(Clone, Default)]
pub(super) struct Args(Vec<(&'static str, String)>);

impl clap::Args for Args {
    fn augment_args(cmd: Command) -> Command {
        let flag = |name: &'static str, value: &'static str, help: &'static str| {
            Arg::new(name)
                .long(name)
                .action(ArgAction::Append)
                .value_name(value)
                .help(help)
        };
        cmd.arg(flag(
            "exclude",
            "PATTERN",
            "Skip matching entries under each folder (repeatable, first match wins)",
        ))
        .arg(flag(
            "include",
            "PATTERN",
            "Keep matches before a broader exclusion (repeatable)",
        ))
        .arg(flag(
            "exclude-from",
            "FILE",
            "Read exclusions here in rule order, one per line (repeatable)",
        ))
    }

    fn augment_args_for_update(cmd: Command) -> Command {
        Self::augment_args(cmd)
    }
}

impl FromArgMatches for Args {
    fn from_arg_matches(matches: &ArgMatches) -> Result<Self, clap::Error> {
        let mut flags = Vec::new();
        for flag in ["include", "exclude", "exclude-from"] {
            if let (Some(indices), Some(values)) =
                (matches.indices_of(flag), matches.get_many::<String>(flag))
            {
                flags.extend(
                    indices
                        .zip(values)
                        .map(|(i, value)| (i, (flag, value.clone()))),
                );
            }
        }
        flags.sort_unstable_by_key(|(index, _)| *index);
        Ok(Self(flags.into_iter().map(|(_, pair)| pair).collect()))
    }

    fn update_from_arg_matches(&mut self, matches: &ArgMatches) -> Result<(), clap::Error> {
        *self = Self::from_arg_matches(matches)?;
        Ok(())
    }
}

impl Args {
    pub(super) fn read(&self) -> anyhow::Result<Rules> {
        let mut rules = Vec::new();
        for (flag, value) in &self.0 {
            if *flag == "exclude-from" {
                let file = std::fs::read_to_string(value).map_err(|e| {
                    Misuse(format!(
                        "Cannot read --exclude-from {value:?} ({e}). Give a readable UTF-8 file."
                    ))
                })?;
                for (line, raw) in file.lines().enumerate() {
                    if raw.starts_with('#') || raw.trim().is_empty() {
                        continue;
                    }
                    let pattern = raw
                        .parse::<Pattern>()
                        .map_err(|e| Misuse(format!("{value}:{}: {e}", line + 1)))?;
                    rules.push((Action::Exclude, pattern));
                }
            } else {
                let action = if *flag == "include" {
                    Action::Include
                } else {
                    Action::Exclude
                };
                rules.push((action, value.parse().map_err(Misuse)?));
            }
        }
        Ok(rules.into_iter().collect())
    }
}

pub(super) fn report(json: bool, place: &str, paths: &BTreeSet<String>) {
    for path in paths {
        if json {
            tell::say(&Line::Excluded { place, path });
        } else {
            eprintln!("excluded  {place}  {path}");
        }
    }
}
