//! Narrows a run whose output a second pass would change down to the
//! smallest rule subset still reproducing it.
//!
//! The search runs each rule alone first and each rule pair after,
//! returning the first subset whose own output a second pass changes. A
//! pair is built in candidate order, the editing rules leading, which
//! [`Pipeline::with_filters`] reads as a set rather than as a seating.

use itertools::Itertools;
use ruff_python_ast::PySourceType;

use crate::{
    pipeline::Pipeline,
    rules::RuleId,
    source::{BUFFER_NAME, Source},
};

/// How many subsets one search probes before it stops and the caller
/// falls back to naming the whole selection. Singles and pairs cover
/// twelve candidates in full under it.
const PROBE_BUDGET: usize = 96;

/// The text of a file under the name and source type a run read it
/// under, which a rule holding back on the file's name reads.
pub(super) struct Reading<'a> {
    pub name: &'a str,
    pub source_type: PySourceType,
    pub text: &'a str,
}

impl<'a> From<&'a str> for Reading<'a> {
    /// A plain module under the buffer's name.
    fn from(text: &'a str) -> Self {
        Self {
            name: BUFFER_NAME,
            source_type: PySourceType::default(),
            text,
        }
    }
}

/// The smallest subset still editing `parsed`, each probe reading
/// `unsettled` without a pipeline run. `None` once neither a single
/// rule nor a pair inside the budget edits it.
pub(super) fn editing_subset(
    candidates: &[RuleId],
    parsed: &Source,
    build: impl Fn(&[RuleId]) -> Pipeline,
) -> Option<Vec<RuleId>> {
    smallest_subset(candidates, |subset| {
        !build(subset).unsettled(parsed).is_empty()
    })
}

/// `build` assembles the pipeline for one subset, each probe reading
/// `original` at that pipeline's target. `None` once neither a single
/// rule nor a pair reproduces on this source.
pub(super) fn reproducing_subset<'a>(
    candidates: &[RuleId],
    original: impl Into<Reading<'a>>,
    build: impl Fn(&[RuleId]) -> Pipeline,
) -> Option<Vec<RuleId>> {
    let original = original.into();
    smallest_subset(candidates, |subset| {
        leaves_an_edit(&build(subset), &original)
    })
}

/// True where a second pass over `pipeline`'s output for `original`
/// still edits. An `original` that does not parse and a run a rule's
/// output is rejected on both answer false.
fn leaves_an_edit(pipeline: &Pipeline, original: &Reading) -> bool {
    let Ok(source) = Source::read(
        original.text.to_owned(),
        original.name,
        original.source_type,
        pipeline.target(),
    ) else {
        return false;
    };
    let Ok(formatted) = pipeline.format(source) else {
        return false;
    };
    !pipeline.unsettled(&formatted).is_empty()
}

/// The smallest subset `probe` answers `true` for, each rule alone
/// first and each rule pair after, capped at the probe budget. `None`
/// once neither reaches it.
fn smallest_subset(
    candidates: &[RuleId],
    probe: impl Fn(&[RuleId]) -> bool,
) -> Option<Vec<RuleId>> {
    let singles = candidates.iter().map(|&rule| vec![rule]);
    let pairs = candidates
        .iter()
        .array_combinations()
        .map(|[&earlier, &later]| vec![earlier, later]);
    singles
        .chain(pairs)
        .take(PROBE_BUDGET)
        .find(|subset| probe(subset))
}

#[cfg(test)]
mod tests {
    use ruff_diagnostics::Edit;

    use super::*;
    use crate::{
        rules::Rule,
        testing::{GroupSentinelRule, breaks_parse, never_settles, parse, replacement},
    };

    const SOURCE: &str = "x = 1\n";

    /// A rule that never settles except where `holds_back` reads the
    /// source it is given as one to leave alone.
    #[derive(Debug)]
    struct HoldsBack {
        holds_back: fn(&Source) -> bool,
        id: RuleId,
    }

    impl Rule for HoldsBack {
        fn apply(&self, source: &Source) -> Vec<Vec<Edit>> {
            if (self.holds_back)(source) {
                Vec::new()
            } else {
                vec![vec![replacement("yy", 0, 1)]]
            }
        }

        fn id(&self) -> RuleId {
            self.id
        }

        fn message(&self) -> &'static str {
            "holding test rule"
        }

        fn preserves_bindings(&self) -> bool {
            false
        }
    }

    /// The subset `reproducing_subset` finds over `SOURCE` read as
    /// `reading`, where `held` holds back on what `holds_back` names and
    /// `plain` never settles anywhere.
    fn found_over(reading: Reading, holds_back: fn(&Source) -> bool) -> Option<Vec<RuleId>> {
        let held = RuleId::from("held");
        let plain = RuleId::from("plain");
        reproducing_subset(&[held, plain], reading, |subset| {
            Pipeline::from_rules(
                subset
                    .iter()
                    .map(|&rule| -> Box<dyn Rule> {
                        if rule == held {
                            Box::new(HoldsBack {
                                holds_back,
                                id: rule,
                            })
                        } else {
                            Box::new(never_settles(rule.as_str()))
                        }
                    })
                    .collect(),
            )
        })
    }

    /// A pipeline over the sentinel rules `subset` names, each slug in
    /// `settles` emitting no edit and every other one never settling.
    fn sentinels(subset: &[RuleId], settles: &[&str]) -> Pipeline {
        let rules = subset
            .iter()
            .map(|&rule| -> Box<dyn Rule> {
                if settles.contains(&rule.as_str()) {
                    Box::new(GroupSentinelRule {
                        groups: Vec::new(),
                        id: rule,
                    })
                } else {
                    Box::new(never_settles(rule.as_str()))
                }
            })
            .collect();
        Pipeline::from_rules(rules)
    }

    #[test]
    fn editing_subset_names_the_rule_still_editing_the_source() {
        let candidates = [RuleId::from("calm-a"), RuleId::from("widener")];
        let parsed = parse(SOURCE);

        let found = editing_subset(&candidates, &parsed, |subset| {
            sentinels(subset, &["calm-a"])
        });

        assert_eq!(found, Some(vec![RuleId::from("widener")]));
    }

    #[test]
    fn reproducing_subset_falls_through_when_every_subset_settles() {
        let candidates = [RuleId::from("calm-a"), RuleId::from("calm-b")];

        let found = reproducing_subset(&candidates, SOURCE, |subset| {
            sentinels(subset, &["calm-a", "calm-b"])
        });

        assert_eq!(found, None);
    }

    #[test]
    fn reproducing_subset_is_none_for_an_empty_candidate_list() {
        let found = reproducing_subset(&[], SOURCE, |subset| sentinels(subset, &[]));

        assert_eq!(found, None);
    }

    #[test]
    fn reproducing_subset_names_a_pair_when_no_rule_reproduces_alone() {
        let candidates = [
            RuleId::from("calm-a"),
            RuleId::from("calm-b"),
            RuleId::from("calm-c"),
        ];
        let together = [RuleId::from("calm-b"), RuleId::from("calm-c")];

        let found = reproducing_subset(&candidates, SOURCE, |subset| {
            if subset == together {
                sentinels(subset, &["calm-b"])
            } else {
                sentinels(subset, &["calm-a", "calm-b", "calm-c"])
            }
        });

        assert_eq!(found, Some(together.to_vec()));
    }

    #[test]
    fn reproducing_subset_names_one_rule_over_the_pair_holding_it() {
        let candidates = [RuleId::from("calm-a"), RuleId::from("widener")];

        let found =
            reproducing_subset(&candidates, SOURCE, |subset| sentinels(subset, &["calm-a"]));

        assert_eq!(found, Some(vec![RuleId::from("widener")]));
    }

    #[test]
    fn reproducing_subset_passes_over_a_source_that_does_not_parse() {
        let candidates = [RuleId::from("widener")];

        let found = reproducing_subset(&candidates, "def foo(", |subset| sentinels(subset, &[]));

        assert_eq!(found, None);
    }

    #[test]
    fn reproducing_subset_passes_over_a_subset_whose_run_is_rejected() {
        let candidates = [RuleId::from("breaks-parse")];

        let found = reproducing_subset(&candidates, SOURCE, |_| {
            Pipeline::from_rules(vec![Box::new(breaks_parse())])
        });

        assert_eq!(found, None);
    }

    #[test]
    fn reproducing_subset_stops_probing_at_the_budget() {
        let candidates = Vec::from_fn(20, |n| RuleId::from(format!("calm-{n}").leak() as &str));
        let probes = std::cell::Cell::new(0usize);

        let found = reproducing_subset(&candidates, SOURCE, |_| {
            probes.set(probes.get() + 1);
            Pipeline::from_rules(Vec::new())
        });

        assert_eq!(found, None);
        assert_eq!(
            probes.get(),
            PROBE_BUDGET,
            "20 candidates offer 210 subsets"
        );
    }

    #[test]
    fn reproducing_subset_leaves_out_a_rule_holding_back_on_the_files_own_path() {
        let found = found_over(
            Reading {
                name: "pkg/__init__.py",
                source_type: PySourceType::Python,
                text: SOURCE,
            },
            |source| source.source_file().name().ends_with("__init__.py"),
        );

        assert_eq!(found, Some(vec![RuleId::from("plain")]));
    }

    #[test]
    fn reproducing_subset_probes_a_stub_under_its_stub_type() {
        let found = found_over(
            Reading {
                name: "pkg/mod.pyi",
                source_type: PySourceType::Stub,
                text: SOURCE,
            },
            |source| source.entry_buffer().1.is_stub(),
        );

        assert_eq!(found, Some(vec![RuleId::from("plain")]));
    }

    #[test]
    fn reproducing_subset_reads_a_bare_text_as_a_plain_module() {
        let found = found_over(Reading::from(SOURCE), |source| {
            source.source_file().name().ends_with("__init__.py")
        });

        assert_eq!(found, Some(vec![RuleId::from("held")]));
    }
}
