//! Collect ordered pattern rules plus file-list, size and age constraints.
//! Expand filter files before opening any source, destination or peer node.
use super::exit::Misuse;
use super::tell::{self, Line};
use clap::{Arg, ArgAction, ArgMatches, Command, FromArgMatches};
use mux::artifact::Timestamp;
use mux::filter::{
    Action, Constraints, Pattern, Rules, normalize_file_entry, parse_duration, parse_size,
};
use std::collections::BTreeSet;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Default)]
pub(super) struct Args {
    ordered: Vec<(&'static str, String)>,
    files_from: Vec<String>,
    min_size: Option<String>,
    max_size: Option<String>,
    min_age: Option<String>,
    max_age: Option<String>,
}

impl clap::Args for Args {
    fn augment_args(cmd: Command) -> Command {
        let many = |name: &'static str, value: &'static str, help: &'static str| {
            Arg::new(name)
                .long(name)
                .action(ArgAction::Append)
                .value_name(value)
                .help(help)
        };
        let one = |name: &'static str, value: &'static str, help: &'static str| {
            Arg::new(name)
                .long(name)
                .action(ArgAction::Set)
                .value_name(value)
                .help(help)
        };
        cmd.arg(many(
            "exclude",
            "PATTERN",
            "Skip matching entries under each folder (repeatable, first match wins)",
        ))
        .arg(many(
            "include",
            "PATTERN",
            "Keep matches before a broader exclusion (repeatable)",
        ))
        .arg(many(
            "exclude-from",
            "FILE",
            "Read exclusions here in rule order, one per line (repeatable)",
        ))
        .arg(many(
            "include-from",
            "FILE",
            "Read inclusions here in rule order, one per line (repeatable)",
        ))
        .arg(many(
            "files-from",
            "FILE",
            "Restrict to exact relative paths listed in this file, one per line (repeatable)",
        ))
        .arg(one(
            "min-size",
            "SIZE",
            "Only include regular files of at least this size (e.g. 10K, 5MiB)",
        ))
        .arg(one(
            "max-size",
            "SIZE",
            "Only include regular files of at most this size (e.g. 100M, 1GiB)",
        ))
        .arg(one(
            "min-age",
            "DURATION",
            "Only include regular files older than or equal to this age (e.g. 7d, 2h)",
        ))
        .arg(one(
            "max-age",
            "DURATION",
            "Only include regular files newer than or equal to this age (e.g. 24h, 30m)",
        ))
    }

    fn augment_args_for_update(cmd: Command) -> Command {
        Self::augment_args(cmd)
    }
}

impl FromArgMatches for Args {
    fn from_arg_matches(matches: &ArgMatches) -> Result<Self, clap::Error> {
        let mut flags = Vec::new();
        for flag in ["include", "exclude", "include-from", "exclude-from"] {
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
        let files_from = matches
            .get_many::<String>("files-from")
            .map(|vals| vals.cloned().collect())
            .unwrap_or_default();
        Ok(Self {
            ordered: flags.into_iter().map(|(_, pair)| pair).collect(),
            files_from,
            min_size: matches.get_one::<String>("min-size").cloned(),
            max_size: matches.get_one::<String>("max-size").cloned(),
            min_age: matches.get_one::<String>("min-age").cloned(),
            max_age: matches.get_one::<String>("max-age").cloned(),
        })
    }

    fn update_from_arg_matches(&mut self, matches: &ArgMatches) -> Result<(), clap::Error> {
        *self = Self::from_arg_matches(matches)?;
        Ok(())
    }
}

fn read_lines(flag: &str, value: &str) -> Result<String, Misuse> {
    std::fs::read_to_string(value).map_err(|e| {
        Misuse(format!(
            "Cannot read --{flag} {value:?} ({e}). Give a readable UTF-8 file."
        ))
    })
}

fn timestamp_ago(now_secs: i64, now_nanos: u32, age_secs: u64) -> Timestamp {
    let delta = i64::try_from(age_secs).unwrap_or(i64::MAX);
    Timestamp {
        seconds: now_secs.saturating_sub(delta),
        nanos: now_nanos,
    }
}

impl Args {
    pub(super) fn read(&self) -> anyhow::Result<Rules> {
        let mut patterns = Vec::new();
        for (flag, value) in &self.ordered {
            if *flag == "exclude-from" || *flag == "include-from" {
                let action = if *flag == "include-from" {
                    Action::Include
                } else {
                    Action::Exclude
                };
                let file = read_lines(flag, value)?;
                for (line, raw) in file.lines().enumerate() {
                    if raw.starts_with('#') || raw.trim().is_empty() {
                        continue;
                    }
                    let pattern = raw
                        .parse::<Pattern>()
                        .map_err(|e| Misuse(format!("{value}:{}: {e}", line + 1)))?;
                    patterns.push((action, pattern));
                }
            } else {
                let action = if *flag == "include" {
                    Action::Include
                } else {
                    Action::Exclude
                };
                patterns.push((action, value.parse().map_err(Misuse)?));
            }
        }
        let files = if self.files_from.is_empty() {
            None
        } else {
            let mut set = BTreeSet::new();
            for value in &self.files_from {
                let file = read_lines("files-from", value)?;
                for (line, raw) in file.lines().enumerate() {
                    if raw.starts_with('#') || raw.trim().is_empty() {
                        continue;
                    }
                    let normalized = normalize_file_entry(raw)
                        .map_err(|e| Misuse(format!("{value}:{}: {e}", line + 1)))?;
                    set.insert(normalized);
                }
            }
            Some(set)
        };
        let min_size = self
            .min_size
            .as_deref()
            .map(parse_size)
            .transpose()
            .map_err(Misuse)?;
        let max_size = self
            .max_size
            .as_deref()
            .map(parse_size)
            .transpose()
            .map_err(Misuse)?;
        if let (Some(min), Some(max)) = (min_size, max_size)
            && min > max
        {
            return Err(Misuse(
                "--min-size cannot be larger than --max-size. Swap or adjust them.".into(),
            )
            .into());
        }
        let min_age = self
            .min_age
            .as_deref()
            .map(parse_duration)
            .transpose()
            .map_err(Misuse)?;
        let max_age = self
            .max_age
            .as_deref()
            .map(parse_duration)
            .transpose()
            .map_err(Misuse)?;
        if let (Some(min), Some(max)) = (min_age, max_age)
            && min > max
        {
            return Err(Misuse(
                "--min-age cannot be larger than --max-age. Swap or adjust them.".into(),
            )
            .into());
        }
        let since = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        let now_secs = i64::try_from(since.as_secs()).unwrap_or(i64::MAX);
        let now_nanos = since.subsec_nanos();
        let constraints = Constraints {
            files,
            min_size,
            max_size,
            modified_before: min_age.map(|age| timestamp_ago(now_secs, now_nanos, age)),
            modified_after: max_age.map(|age| timestamp_ago(now_secs, now_nanos, age)),
        };
        Ok(Rules::new(patterns, constraints))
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
