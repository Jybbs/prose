//! The test support the `prose` integration binaries share, covering the
//! fixture harness that builds each case's pipeline and snapshot settings,
//! the corpus-sweep surface the settle, subset, and import probes read, and
//! the diff excerpts and defect tallies their reports render.

use std::{ffi::OsStr, io::ErrorKind, path::Path};

use prose::{config::Config, pipeline::Pipeline, rules::RuleId};
use serde::Deserialize;

mod diff;
mod sweep;
mod tally;

pub use diff::{excerpt, unified_diff};
pub use sweep::{
    Absorbing, TARGETS, WIDTHS, WIDTHS_VAR, corpus, corpus_root, env_list, env_list_of,
    note_verified, open_slot, pointed_corpus, python_files, report_verified, repro_command,
    setting, swept, target_name, target_names, targets_or, unread, verifying, watch_for_a_runaway,
    widths_or,
};
use tally::more;
pub use tally::{Hit, SHOWN, Tally, remainder, with_rest};

/// The tree holding every fixture case.
pub const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../tests/rust/fixtures");

/// Per-fixture flags read from the sidecar TOML's `[harness]` table,
/// independent of the prose config the rule itself consumes.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct HarnessOptions {
    rules: Vec<RuleId>,
    pub skip_ruff_coexistence: bool,
    /// How many trips a case's runs take, one unless the case's input
    /// settles only once a later rule's edits reach an earlier rule.
    pub trips: Option<usize>,
}

/// Returns the pipeline that exercises a fixture directory, each run
/// taking one trip unless the sidecar sets `[harness] trips`, so a rule
/// that edits its own output fails the case.
///
/// `composition` fixtures pin a named subset of rules and the sidecar's
/// `[harness] rules = [...]` field selects exactly that subset, so the
/// snapshot reflects only the listed rules. `notebook`, `suppression`,
/// and `thematic` fixtures exercise the full default pipeline.
/// `binding_analysis` and `identity` run an empty pipeline because their
/// fixtures pin parser and no-op behavior. Every other directory matches
/// a rule slug and runs that rule beside any the sidecar's
/// `[harness] rules` lists, every other rule resolving to off.
pub fn build_pipeline(directory: &str, config: &Config, harness: &HarnessOptions) -> Pipeline {
    let pipeline = match directory {
        "composition" => subset(config, &harness.rules),
        "notebook" | "suppression" | "thematic" => Pipeline::with_defaults(config).trips(1),
        "binding_analysis" | "identity" => Pipeline::empty(),
        _ => {
            let own: RuleId = directory.replace('_', "-").parse().unwrap_or_else(|_| {
                panic!("no rule registered for fixture directory `{directory}`")
            });
            subset(config, &[&[own], harness.rules.as_slice()].concat())
        }
    };
    match harness.trips {
        Some(trips) => pipeline.trips(trips),
        None => pipeline,
    }
}

pub fn case_name(path: &Path) -> &str {
    path.parent()
        .and_then(Path::file_name)
        .and_then(OsStr::to_str)
        .expect("fixture path has a case directory")
}

pub fn domain_name(path: &Path) -> &str {
    path.parent()
        .map(case_name)
        .expect("fixture path has a domain directory")
}

/// Reads a fixture's `config.toml` sidecar as a `prose.toml` document, lifting
/// the `[harness]` table out before the remainder deserializes into `Config`,
/// so the prose config sits at the document root the way a real `prose.toml`
/// carries it. A sidecar with no prose keys resolves to `Config::default`.
pub fn fixture_inputs(path: &Path) -> (Config, HarnessOptions) {
    let Some(contents) = sidecar_contents(path) else {
        return Default::default();
    };
    let mut table: toml::Table =
        toml::from_str(&contents).unwrap_or_else(|e| panic!("parse sidecar TOML: {e}"));
    let harness: HarnessOptions = table
        .remove("harness")
        .map(|section| {
            section
                .try_into()
                .unwrap_or_else(|e| panic!("parse sidecar harness section: {e}"))
        })
        .unwrap_or_default();
    let config: Config = toml::Value::Table(table)
        .try_into()
        .unwrap_or_else(|e| panic!("parse sidecar config: {e}"));
    (config, harness)
}

/// Runs `f` with `insta` keeping each snapshot in the case directory that
/// holds `path`, under the `fixtures/` tree beside the test file making the
/// assertion.
pub fn in_snapshot_dir(path: &Path, f: impl FnOnce()) {
    insta::with_settings!({
        input_file => path,
        snapshot_path => format!("fixtures/{}/{}", domain_name(path), case_name(path)),
        prepend_module_to_snapshot => false,
        snapshot_suffix => "",
    }, {
        f();
    });
}

/// A pipeline carrying exactly `rules`, bypassing each one's `enabled`
/// flag the way a `--select` run does and taking one trip a run.
pub fn subset(config: &Config, rules: &[RuleId]) -> Pipeline {
    Pipeline::with_filters(config, rules, &[]).trips(1)
}

fn sidecar_contents(path: &Path) -> Option<String> {
    let sidecar = path.with_file_name("config.toml");
    match fs_err::read_to_string(&sidecar) {
        Ok(c) => Some(c),
        Err(e) if e.kind() == ErrorKind::NotFound => None,
        Err(e) => panic!("read sidecar: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    #[rstest]
    #[case::a_full_pipeline("thematic", "[harness]\n", false)]
    #[case::a_named_subset(
        "composition",
        "[harness]\nrules = [\"reflow-parentheses\", \"reflow-calls\"]\n",
        true
    )]
    #[case::a_rule_beside_the_one_a_sidecar_lists(
        "reflow_parentheses",
        "[harness]\nrules = [\"reflow-calls\"]\n",
        true
    )]
    fn build_pipeline_leaves_a_second_trip_for_the_case_to_fail(
        #[case] directory: &str,
        #[case] sidecar: &str,
        #[case] late_seat: bool,
    ) {
        let table: toml::Table = toml::from_str(sidecar).expect("the sidecar parses");
        let harness = table["harness"].clone().try_into().expect("it reads");
        let mut config = Config::default();
        config.rules.reflow_spanning_parentheses.enabled = late_seat;
        let pipeline = build_pipeline(directory, &config, &harness);
        let src = "third = (\n    compute(a,\n        b).attr\n)\n";

        let (formatted, _, trips) = pipeline
            .run(src.parse().expect("it parses"))
            .expect("the run succeeds");

        let own: RuleId = "reflow-parentheses".parse().expect("it is a rule");
        assert!(trips.capped);
        assert_eq!(pipeline.unsettled(&formatted), [own]);
    }
}
