//! Module-scope constant banding. Hoists single-name assignments into a
//! leading band below the imports and a trailing band beneath the
//! definitions, declining whenever the assembled order would seat an
//! eager reference ahead of its definition. The rule walks the module
//! body and each module-scope compound arm, applying the [`plan`]
//! analysis and emitting one fix group per banded body, or one per cell
//! over a notebook.

use ruff_diagnostics::Edit;
use ruff_python_ast::{PythonVersion, Stmt};
use ruff_text_size::TextRange;

use self::{analysis::module_band_plan, bander::Bander, plan::ImportBand};
use crate::{
    config::Config,
    primitives::{
        orderer::{Seatings, any_sibling_shares_line, member_blocks},
        sections::Sections,
        tiering::Annotations,
    },
    rules::{Rule, RuleId, prune_inert_imports::DirectiveGate},
    source::Source,
};

mod analysis;
mod bander;
mod plan;

pub(crate) use self::plan::Carry;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct BandConstants {
    code_width: usize,
    /// The gate `prune-inert-imports` drops the future import behind.
    directive: Option<DirectiveGate>,
    first_party: Vec<String>,
    group_imports: bool,
    group_subcategories: bool,
    max_tiers: Option<usize>,
    target_version: Option<PythonVersion>,
}

impl BandConstants {
    pub(crate) const MESSAGE: &'static str = "gather module constants into bands below the imports";

    pub(crate) const PRESERVES_BINDINGS: bool = false;

    pub(crate) const PRESERVES_TREE: bool = false;

    pub(crate) fn from_config(config: &Config) -> Self {
        let rules = &config.rules.band_constants;
        Self {
            code_width: config.code_width(),
            directive: DirectiveGate::pruning(config),
            first_party: config.first_party(),
            group_imports: config.group_imports_enabled(),
            group_subcategories: rules.group_subcategories,
            max_tiers: rules.max_tiers.cap(),
            target_version: config.target_version,
        }
    }

    /// The timing of the annotations of `source`'s module under the
    /// rule's target. A module whose future import `prune-inert-imports`
    /// would drop once the order seated at the stringified timing leaves
    /// it inert reads at the timing it takes without the import, keeping
    /// the order that holds the import.
    pub(crate) fn annotations(&self, source: &Source) -> Annotations {
        match Annotations::of(&source.ast().body, self.target_version) {
            Annotations::Stringified
                if self.directive.as_ref().is_some_and(|gate| {
                    DirectiveGate::drops_from(source)
                        && gate.clears(source, Some(self), Annotations::Stringified)
                }) =>
            {
                Annotations::under(self.target_version)
            }
            timing => timing,
        }
    }

    /// The order the rule seats `body` in, forecast for a rule seated
    /// ahead of it, beside the import bands it sorts and every comment
    /// the banding carries onto another member. A band holds the
    /// imports of one region once the hoist seats every constant
    /// between two of them below the run, each annotation counting at
    /// the timing `annotations` sets. `None` when a sibling shares a
    /// line or the plan declines the body.
    pub(crate) fn forecast(
        &self,
        source: &Source,
        body: &[Stmt],
        outer: TextRange,
        annotations: Annotations,
    ) -> Option<Bands> {
        if any_sibling_shares_line(source, body) {
            return None;
        }
        let blocks = member_blocks(source, body, outer);
        let sections = Sections::of(source, &blocks);
        let order: Vec<usize> = (0..body.len()).collect();
        Some(
            module_band_plan(source, body, &blocks, self, annotations)?
                .forecast(body, blocks, &sections, self, &order),
        )
    }

    /// Collects the rows of every module-scope body the rule seats other
    /// than as written, keyed by the start of the body's first statement,
    /// each slot in the order the band seats it beside whether it opens on
    /// the line directly below the slot before it.
    pub(crate) fn seatings(&self, source: &Source) -> Seatings {
        let body = &source.ast().body;
        let mut seatings = Seatings::default();
        if !body.is_empty() {
            Bander::of(self, source).seat(body, source.module_range(), &mut seatings);
        }
        seatings
    }
}

impl Rule for BandConstants {
    fn apply(&self, source: &Source) -> Vec<Vec<Edit>> {
        let body = &source.ast().body;
        if body.is_empty() {
            return Vec::new();
        }
        Bander::of(self, source).band_edits(body, source.module_range())
    }

    fn id(&self) -> RuleId {
        Self::SLUG
    }
}

/// The seating forecast over one body: its member blocks, the comments
/// the banding carries between members, the import bands it sorts, and
/// the body indices in the order the band seats them.
pub(crate) struct Bands {
    pub(crate) blocks: Vec<TextRange>,
    pub(crate) carries: Vec<Carry>,
    pub(crate) imports: Vec<ImportBand>,
    pub(crate) order: Vec<usize>,
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;
    use crate::testing::{at, parse};

    /// A class whose body annotation reads `Foo`, bound by an import
    /// below it beside a constant observing `Foo`, under the future
    /// import the stringified order would leave inert.
    const CLASS_ABOVE_ITS_IMPORT: &str = "from __future__ import annotations\n\n\nclass P(dict):\n    x: Foo.sep\n\n\nY = Foo.sep\n\n\nfrom os import path as Foo\n";

    /// `rule`'s forecast over the whole module body of `source`.
    fn module_forecast(
        rule: &BandConstants,
        source: &Source,
        annotations: Annotations,
    ) -> Option<Bands> {
        rule.forecast(
            source,
            &source.ast().body,
            source.module_range(),
            annotations,
        )
    }

    #[rstest]
    #[case::import_the_band_would_clear_reads_without_it(
        CLASS_ABOVE_ITS_IMPORT,
        None,
        true,
        true,
        Annotations::Eager
    )]
    #[case::py314_import_the_band_would_clear_reads_lazily(
        CLASS_ABOVE_ITS_IMPORT,
        Some(PythonVersion::PY314),
        true,
        true,
        Annotations::Lazy
    )]
    #[case::import_the_band_leaves_needed_stays_stringified(
        "from __future__ import annotations\n\n\ndef visit(node: Node) -> Node:\n    return node\n\n\nclass Node:\n    pass\n",
        None,
        true,
        true,
        Annotations::Stringified
    )]
    #[case::inert_import_reads_without_it(
        "from __future__ import annotations\n\nAlias = int\n\n\ndef convert(value: Alias) -> Alias:\n    return value\n",
        None,
        true,
        true,
        Annotations::Eager
    )]
    #[case::import_stays_stringified_with_pruning_off(
        CLASS_ABOVE_ITS_IMPORT,
        None,
        false,
        true,
        Annotations::Stringified
    )]
    #[case::import_stays_stringified_while_unreferenced_imports_stay(
        CLASS_ABOVE_ITS_IMPORT,
        None,
        true,
        false,
        Annotations::Stringified
    )]
    #[case::import_a_noqa_holds_stays_stringified(
        "from __future__ import annotations  # noqa: F401\n\n\nclass P(dict):\n    x: Foo.sep\n\n\nY = Foo.sep\n\n\nfrom os import path as Foo\n",
        None,
        true,
        true,
        Annotations::Stringified
    )]
    #[case::import_a_file_pragma_holds_stays_stringified(
        "# ruff: noqa: F401\nfrom __future__ import annotations\n\n\nclass P(dict):\n    x: Foo.sep\n\n\nY = Foo.sep\n\n\nfrom os import path as Foo\n",
        None,
        true,
        true,
        Annotations::Stringified
    )]
    #[case::import_dunder_all_lists_stays_stringified(
        "from __future__ import annotations\n\n__all__ = [\"P\", \"annotations\"]\n\n\nclass P(dict):\n    x: Foo.sep\n\n\nY = Foo.sep\n\n\nfrom os import path as Foo\n",
        None,
        true,
        true,
        Annotations::Stringified
    )]
    #[case::import_a_self_alias_holds_stays_stringified(
        "from __future__ import annotations as annotations\n\n\nclass P(dict):\n    x: Foo.sep\n\n\nY = Foo.sep\n\n\nfrom os import path as Foo\n",
        None,
        true,
        true,
        Annotations::Stringified
    )]
    #[case::import_a_skip_directive_holds_stays_stringified(
        "from __future__ import annotations  # prose: skip\n\n\nclass P(dict):\n    x: Foo.sep\n\n\nY = Foo.sep\n\n\nfrom os import path as Foo\n",
        None,
        true,
        true,
        Annotations::Stringified
    )]
    #[case::import_an_off_region_holds_stays_stringified(
        "# prose: off\nfrom __future__ import annotations\n# prose: on\n\n\nclass P(dict):\n    x: Foo.sep\n\n\nY = Foo.sep\n\n\nfrom os import path as Foo\n",
        None,
        true,
        true,
        Annotations::Stringified
    )]
    #[case::module_without_the_import_reads_eagerly(
        "x: int = 1\n",
        None,
        true,
        true,
        Annotations::Eager
    )]
    fn annotations_read_a_kept_future_import_by_the_order_it_leaves(
        #[case] src: &str,
        #[case] target: Option<PythonVersion>,
        #[case] prunes: bool,
        #[case] drops_unreferenced: bool,
        #[case] expected: Annotations,
    ) {
        let mut config = Config {
            target_version: target,
            ..Config::default()
        };
        config.rules.prune_inert_imports.enabled = prunes;
        config.rules.prune_inert_imports.drop_unreferenced = drops_unreferenced;
        let rule = BandConstants::from_config(&config);
        assert_eq!(rule.annotations(&parse(src)), expected);
    }

    #[rstest]
    #[case::eager_annotation_anchors_the_observed_site(Annotations::Eager, vec![0, 1, 2])]
    #[case::lazy_annotation_frees_the_observed_site(Annotations::Lazy, vec![2, 1, 0])]
    #[case::stringified_annotation_frees_the_observed_site(Annotations::Stringified, vec![2, 1, 0])]
    fn forecast_reads_annotations_at_the_timing_given(
        #[case] annotations: Annotations,
        #[case] order: Vec<usize>,
    ) {
        let source =
            parse("def f(x: Foo.Bar):\n    pass\n\n\nY = Foo.Bar\n\n\nfrom m import Foo\n");
        let rule = BandConstants::from_config(&Config::default());
        let bands = module_forecast(&rule, &source, annotations).expect("the body bands");
        assert_eq!(bands.order, order);
    }

    #[rstest]
    #[case::hoist_joins_the_runs("from p import a\nX = 1\nfrom q import b\n\nprint(a, b, X)\n", Some((vec![0, 2], 0, 0)))]
    #[case::sort_reseats_the_head("from .p import a\nfrom ..q import b\n", Some((vec![0, 1], 0, 1)))]
    #[case::group_partition_heads_the_band(
        "from p import a\n# c\nimport q.r\nimport q as s\n",
        Some((vec![0, 1, 2], 1, 2)),
    )]
    #[case::pinned_anchor_splits_the_band("from p import a\nprint(a)\nfrom q import b\n", Some((vec![0], 0, 0)))]
    #[case::own_comment_keeps_the_head("# c\nfrom .p import a\n# d\nfrom ..q import b\n", Some((vec![0, 1], 0, 0)))]
    #[case::shared_line_declines("from p import a; from q import b\n", None)]
    fn forecast_reads_the_band_the_hoist_seats(
        #[case] src: &str,
        #[case] first: Option<(Vec<usize>, usize, usize)>,
    ) {
        let source = parse(src);
        let rule = BandConstants::from_config(&Config::default());
        let bands = module_forecast(&rule, &source, Annotations::Eager);
        assert_eq!(
            bands.and_then(|bands| {
                bands
                    .imports
                    .into_iter()
                    .next()
                    .map(|band| (band.slots, band.head, band.sorted_head))
            }),
            first,
        );
    }

    #[rstest]
    #[case::sort_reseats_the_heading("# heads the run\nfrom .p import a\nfrom ..q import b\n", Some((0, 1, false)))]
    #[case::run_binds_back_as_a_trailer("import os\n# documents os\n\nfrom x import y\n", Some((1, 0, true)))]
    #[case::run_binds_back_above_a_wide_line("import os\n# documents os at a length the line cannot take within the width\n\nfrom x import y\n", Some((1, 0, false)))]
    #[case::each_import_keeps_its_own_comment(
        "# heads the run\nfrom .p import a\n# second\nfrom ..q import b\n",
        None
    )]
    #[case::heading_stays_on_the_sorted_head(
        "# heads the run\nfrom ..q import b\nfrom .p import a\n",
        None
    )]
    fn forecast_reads_the_comment_the_banding_carries(
        #[case] src: &str,
        #[case] first: Option<(usize, usize, bool)>,
    ) {
        let source = parse(src);
        let rule = BandConstants {
            code_width: 40,
            ..BandConstants::from_config(&Config::default())
        };
        let bands = module_forecast(&rule, &source, Annotations::Eager);
        assert_eq!(
            bands.and_then(|bands| {
                bands
                    .carries
                    .first()
                    .map(|carry| (carry.absorbs, carry.carrier, carry.trails))
            }),
            first,
        );
    }

    #[rstest]
    #[case::inert_constant_leads(
        "def convert(value: Alias) -> Alias:\n    return value\n\n\nAlias = int\n",
        vec![1, 0]
    )]
    #[case::import_leads(
        "def convert(value: Sequence) -> Sequence:\n    return value\n\n\nfrom collections.abc import Sequence\n",
        vec![1, 0]
    )]
    #[case::effectful_constant_pins("def convert(value: Alias) -> Alias:\n    return value\n\n\nAlias = build()\n", vec![0, 1])]
    #[case::trailing_constant_declines_under_its_reader(
        "def convert(value: Alias) -> Alias:\n    return value\n\n\nAlias = convert\n",
        vec![0, 1]
    )]
    fn forecast_seats_the_body_as_the_band_lays_it_out(
        #[case] src: &str,
        #[case] order: Vec<usize>,
    ) {
        let source = parse(src);
        let rule = BandConstants::from_config(&Config::default());
        let bands = module_forecast(&rule, &source, Annotations::Eager).expect("the body bands");
        assert_eq!(bands.order, order);
    }

    #[rstest]
    #[case::arm(
        "if True:\n    _openers = {}\n    CHECK_DELAY = 100\n",
        "_openers",
        Some(vec![(1, false), (0, true)]),
    )]
    #[case::banded("CHECK_DELAY = 100\n_openers = {}\n", "CHECK_DELAY", None)]
    #[case::reseated(
        "_openers = {}\nCHECK_DELAY = 100\n",
        "_openers",
        Some(vec![(1, false), (0, true)]),
    )]
    fn seatings_record_a_body_the_band_seats_other_than_as_written(
        #[case] src: &str,
        #[case] first: &str,
        #[case] expected: Option<Vec<(usize, bool)>>,
    ) {
        let source = parse(src);
        let seatings = BandConstants::from_config(&Config::default()).seatings(&source);

        assert_eq!(
            seatings.get(&at(source.text(), first).start()).cloned(),
            expected
        );
    }
}
