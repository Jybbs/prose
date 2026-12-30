//! Renders the delta between a stage's base and head cycles at each width.
//!
//! Reads `<stage>/.git/base-<width>.ndjson` and `head-<width>.ndjson`, each
//! carrying a run's summary record, one `{code, filename}` record per fix,
//! and one whose code is null per file its target's syntax refused, and
//! renders per width the rules whose firing count moved, sorted by the
//! size of the move, the files each rule newly fires on or no longer fires
//! on, and git's diffstat between the two recorded trees, each named by the
//! tree id in `<stage>/.git/<side>-<width>`.

use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet},
    error::Error,
    path::{Path, PathBuf},
    process::Command,
};

use clap::Parser;
use itertools::Itertools;
use rustc_hash::FxHashMap;
use serde::Deserialize;
use serde_json::Deserializer;
use tabled::{builder::Builder, settings::Style};

/// The name a movement line gives the refused files, which no rule slug can
/// spell.
const REFUSED: &str = "syntax error";

/// How many files a movement line names before it counts the rest.
const SHOWN: usize = 3;

/// Renders the delta between a stage's base and head cycles.
#[derive(Parser)]
struct Args {
    /// The stage holding both cycles' trees and records.
    stage: PathBuf,
    /// The widths to report, one section apiece.
    #[arg(required = true)]
    widths: Vec<String>,
}

/// One cycle's summary record and the files each rule fired on, with the
/// refused files under [`REFUSED`].
#[derive(Default)]
struct Cycle {
    counts: BTreeMap<String, u64>,
    fired: FxHashMap<String, BTreeSet<String>>,
}

impl Cycle {
    /// Reads one cycle's records out of the file at `path`, folding each into
    /// the counts or into the per-rule file set.
    fn read(path: &Path) -> Result<Self, Box<dyn Error>> {
        let mut cycle = Self::default();
        for record in Deserializer::from_str(&fs_err::read_to_string(path)?).into_iter::<Record>() {
            match record? {
                Record::Fix(Fix { code, filename }) => {
                    let code = code.unwrap_or_else(|| REFUSED.to_owned());
                    cycle.fired.entry(code).or_default().insert(filename);
                }
                Record::Tagged(Tagged::Summary { rules_fired }) => cycle.counts = rules_fired,
            }
        }
        Ok(cycle)
    }
}

/// The rule and the file one fix landed in, where a refused file's code is an
/// explicit null. The `deserialize_with` keeps serde from reading an absent
/// `code` as that null.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Fix {
    #[serde(deserialize_with = "Option::deserialize")]
    code: Option<String>,
    filename: String,
}

/// One line of a cycle's stream, where a line holding any key beyond a fix's
/// own is read by its `kind`.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum Record {
    Fix(Fix),
    Tagged(Tagged),
}

/// The two cycles one width compares, rendered as terminal text.
struct Report {
    base: Cycle,
    head: Cycle,
    stage: PathBuf,
    width: String,
}

impl Report {
    /// Reads both sides of one width out of the stage.
    fn read(stage: &Path, width: &str) -> Result<Self, Box<dyn Error>> {
        let side = |name: &str| stage.join(".git").join(format!("{name}-{width}.ndjson"));
        Ok(Self {
            base: Cycle::read(&side("base"))?,
            head: Cycle::read(&side("head"))?,
            stage: stage.to_owned(),
            width: width.to_owned(),
        })
    }

    /// Renders as a table the rules whose firing count moved, largest move first.
    fn counts(&self) -> String {
        let moved = self
            .base
            .counts
            .keys()
            .chain(self.head.counts.keys())
            .unique()
            .filter_map(|slug| {
                let before = self.base.counts.get(slug).copied().unwrap_or(0);
                let after = self.head.counts.get(slug).copied().unwrap_or(0);
                let delta = i128::from(after) - i128::from(before);
                (delta != 0).then_some((slug, before, after, delta))
            })
            .sorted_by_key(|&(slug, _, _, delta)| (Reverse(delta.abs()), slug))
            .collect_vec();
        if moved.is_empty() {
            return indented("every rule fired the same number of times");
        }
        let mut table = Builder::default();
        table.push_record(["Rule", "Base", "Head", "Delta"]);
        for (slug, before, after, delta) in moved {
            table.push_record([
                slug.clone(),
                before.to_string(),
                after.to_string(),
                format!("{delta:+}"),
            ]);
        }
        indented(&table.build().with(Style::blank()).to_string())
    }

    /// Returns git's own diffstat between the two recorded trees, capped at
    /// five files.
    fn diffstat(&self) -> Result<String, Box<dyn Error>> {
        let text = git(
            &self.stage,
            &[
                "diff-tree",
                "-r",
                "--stat-count=5",
                "--stat",
                &self.tree("base")?,
                &self.tree("head")?,
            ],
        )?;
        let trimmed = text.lines().map(str::trim).join("\n");
        Ok(section(&trimmed, "no file differs"))
    }

    /// Names the files each rule newly fires on or no longer fires on.
    fn movements(&self) -> String {
        let empty = BTreeSet::new();
        let moves = self
            .base
            .fired
            .keys()
            .chain(self.head.fired.keys())
            .unique()
            .flat_map(|slug| {
                let base = self.base.fired.get(slug).unwrap_or(&empty);
                let head = self.head.fired.get(slug).unwrap_or(&empty);
                [
                    ("newly fires", head.difference(base).cloned().collect_vec()),
                    (
                        "no longer fires",
                        base.difference(head).cloned().collect_vec(),
                    ),
                ]
                .into_iter()
                .filter(|(_, files)| !files.is_empty())
                .map(move |(verb, files)| (slug, verb, files))
            })
            .sorted_by_key(|(slug, verb, files)| (Reverse(files.len()), *slug, *verb))
            .collect_vec();
        let rendered = moves
            .iter()
            .map(|(slug, verb, files)| {
                let plural = if files.len() > 1 { "s" } else { "" };
                let count = files.len();
                let names = Self::named(files);
                format!("{slug} {verb} on {count} file{plural} ({names})")
            })
            .join("\n");
        section(&rendered, "every rule fires on the same files")
    }

    /// Lists the first [`SHOWN`] of `files` and counts the rest.
    fn named(files: &[String]) -> String {
        let names = files.iter().take(SHOWN).join(", ");
        match files.len().saturating_sub(SHOWN) {
            0 => names,
            rest => format!("{names}, and {rest} more"),
        }
    }

    /// Renders the width's heading, count table, movements, and diffstat.
    fn render(&self) -> Result<String, Box<dyn Error>> {
        let diffstat = self.diffstat()?;
        Ok(format!(
            "width {}\n{}{}{diffstat}",
            self.width,
            self.counts(),
            self.movements()
        ))
    }

    /// Reads the tree id the stage recorded for one side of this width.
    fn tree(&self, side: &str) -> Result<String, Box<dyn Error>> {
        let path = self
            .stage
            .join(".git")
            .join(format!("{side}-{}", self.width));
        Ok(fs_err::read_to_string(path)?.trim().to_owned())
    }
}

/// A line named by its `kind`, where the summary carries the per-rule counts.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
enum Tagged {
    Summary { rules_fired: BTreeMap<String, u64> },
}

/// Runs `git` with `args` inside `dir`, failing on a nonzero exit.
fn git(dir: &Path, args: &[&str]) -> Result<String, Box<dyn Error>> {
    let run = Command::new("git").current_dir(dir).args(args).output()?;
    if !run.status.success() {
        return Err(format!(
            "git {} exited {}: {}",
            args.join(" "),
            run.status,
            String::from_utf8_lossy(&run.stderr).trim()
        )
        .into());
    }
    Ok(String::from_utf8(run.stdout)?)
}

/// Renders `text` as indented lines.
fn indented(text: &str) -> String {
    text.lines().flat_map(|line| ["  ", line, "\n"]).collect()
}

fn main() -> Result<(), Box<dyn Error>> {
    let args = Args::parse();
    for width in &args.widths {
        print!("{}", Report::read(&args.stage, width)?.render()?);
    }
    Ok(())
}

/// Renders `text` indented, or `empty` where there is nothing to render.
fn section(text: &str, empty: &str) -> String {
    indented(if text.is_empty() { empty } else { text })
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use super::*;

    struct Scratch(PathBuf);

    impl Drop for Scratch {
        fn drop(&mut self) {
            drop(fs_err::remove_dir_all(&self.0));
        }
    }

    /// Renders the count table between two cycles of the given rule counts.
    fn counted(base: &[(&str, u64)], head: &[(&str, u64)]) -> String {
        let cycle = |counts: &[(&str, u64)]| Cycle {
            counts: counts
                .iter()
                .map(|&(slug, count)| (slug.to_owned(), count))
                .collect(),
            ..Cycle::default()
        };
        Report {
            base: cycle(base),
            head: cycle(head),
            stage: PathBuf::new(),
            width: "88".to_owned(),
        }
        .counts()
    }

    fn recorded() -> Cycle {
        let record = "../tests/scripts/fixtures/delta/record.ndjson";
        Cycle::read(&Path::new(env!("CARGO_MANIFEST_DIR")).join(record)).unwrap()
    }

    #[test]
    fn counts_render_each_move_across_the_unsigned_range() {
        let halfway = 1 << 63;
        for (before, after, delta) in [
            (0, halfway, "+9223372036854775808"),
            (0, u64::MAX, "+18446744073709551615"),
            (halfway - 1, 0, "-9223372036854775807"),
            (halfway, 0, "-9223372036854775808"),
            (halfway, halfway - 1, "-1"),
            (u64::MAX, 0, "-18446744073709551615"),
        ] {
            let text = counted(&[("align-equals", before)], &[("align-equals", after)]);
            let row = text.lines().last().unwrap().split_whitespace();

            assert_eq!(
                row.collect_vec(),
                [
                    "align-equals",
                    before.to_string().as_str(),
                    after.to_string().as_str(),
                    delta
                ]
            );
        }
    }

    #[test]
    fn counts_sort_the_widest_move_first() {
        let text = counted(
            &[("align-colons", 1), ("align-equals", u64::MAX)],
            &[("align-colons", 3), ("wrap-docstrings", 1 << 63)],
        );
        let slugs = text
            .lines()
            .skip(1)
            .filter_map(|line| line.split_whitespace().next());

        assert_eq!(
            slugs.collect_vec(),
            ["align-equals", "wrap-docstrings", "align-colons"]
        );
    }

    #[test]
    fn cycle_reads_the_counts_and_the_refused_file_record_writes() {
        let cycle = recorded();
        let slugs = ["align-equals", "band-constants", "miscased-constants"];

        assert_eq!(
            cycle.counts,
            slugs.map(|slug| (slug.to_owned(), 1)).into_iter().collect()
        );
        assert_eq!(cycle.fired.len(), slugs.len() + 1);
        assert_eq!(
            cycle.fired[REFUSED],
            BTreeSet::from(["refused.py".to_owned()])
        );
    }

    #[test]
    fn diffstat_reads_base_to_head_and_caps_the_files() {
        let stage = std::env::temp_dir().join(format!("delta-diffstat-{}", std::process::id()));
        fs_err::create_dir_all(&stage).unwrap();
        let _scratch = Scratch(stage.clone());
        git(&stage, &["init", "-q"]).unwrap();
        for (side, text) in [("base", "x\n"), ("head", "x\ny\nz\n")] {
            for name in ["a", "b", "c", "d", "e", "f"] {
                fs_err::write(stage.join(format!("{name}.py")), text).unwrap();
            }
            git(&stage, &["add", "--all"]).unwrap();
            let tree = git(&stage, &["write-tree"]).unwrap();
            fs_err::write(stage.join(format!(".git/{side}-88")), tree).unwrap();
        }
        let report = Report {
            base: Cycle::default(),
            head: Cycle::default(),
            stage: stage.clone(),
            width: "88".to_owned(),
        };
        let stat = report.diffstat().unwrap();

        assert!(stat.contains("6 files changed, 12 insertions(+)"), "{stat}");
        assert!(!stat.contains("(-)"), "{stat}");
        assert_eq!(stat.matches(".py").count(), 5);
    }

    #[test]
    fn exponent_rule_count_is_no_record() {
        let summary = r#"{"kind":"summary","rules_fired":{"align-equals":1e0}}"#;
        assert!(serde_json::from_str::<Record>(summary).is_err());
    }

    #[test]
    fn fix_of_another_shape_is_no_record() {
        for line in [
            r#"{"filename":"a.py"}"#,
            r#"{"code":null}"#,
            r#"{"code":null,"filename":"\ud800.py"}"#,
            r#"{"code":null,"filename":"a.py","kind":"syntax_error"}"#,
            r#"{"code":null,"filename":"a.py","kind":"summary","rules_fired":null}"#,
        ] {
            assert!(serde_json::from_str::<Record>(line).is_err(), "{line}");
        }
    }

    #[test]
    fn movements_name_a_newly_refused_file() {
        let mut base = recorded();
        base.fired.remove(REFUSED);
        let report = Report {
            base,
            head: recorded(),
            stage: PathBuf::new(),
            width: "88".to_owned(),
        };
        assert_eq!(
            report.movements(),
            "  syntax error newly fires on 1 file (refused.py)\n"
        );
    }

    #[test]
    fn named_counts_the_files_past_the_cap() {
        let files: Vec<String> = (1..=5).map(|n| format!("f{n}.py")).collect();
        assert_eq!(Report::named(&files), "f1.py, f2.py, f3.py, and 2 more");
    }

    #[test]
    fn named_lists_every_file_at_the_cap() {
        let files: Vec<String> = (1..=3).map(|n| format!("f{n}.py")).collect();
        assert_eq!(Report::named(&files), "f1.py, f2.py, f3.py");
    }

    #[test]
    fn section_falls_back_where_there_is_nothing() {
        assert_eq!(section("", "nothing"), "  nothing\n");
    }

    #[test]
    fn section_indents_its_text() {
        assert_eq!(section("one\ntwo", "nothing"), "  one\n  two\n");
    }

    #[test]
    fn summary_naming_a_code_and_a_file_keeps_its_counts() {
        let line = r#"{"code":null,"filename":"a.py","kind":"summary","rules_fired":{"x":1}}"#;
        assert_matches!(
            serde_json::from_str(line).unwrap(),
            Record::Tagged(Tagged::Summary { rules_fired }) if rules_fired["x"] == 1
        );
    }
}
