//! The runs a merge gathers within and the fold forecasts other rules
//! read: the import runs as written or as the bands `band-constants`
//! sorts, the merge groups they hold, and the landing a comment-led
//! drop takes once a fold clears its statement.

use std::cell::OnceCell;

use ruff_diagnostics::Edit;
use ruff_python_ast::{Stmt, StmtImportFrom};
use ruff_text_size::{Ranged, TextRange};
use rustc_hash::FxHashMap;

use super::{ReflowImports, own_line_indent};
use crate::{
    config::Config,
    primitives::{
        comments::comments_held_by,
        imports::{
            Dropping, ModuleKey, fold_landing, import_runs, is_star, module_key,
            prune_import_statements, stands_alone,
        },
        orderer::member_blocks,
        slots::slot_positions,
    },
    rules::{
        RuleId,
        band_constants::{BandConstants, Bands, Carry},
    },
    source::Source,
};

/// The same-module merges and row splits `reflow-imports` makes and the
/// import bands `band-constants` heads, forecast by a rule seated ahead
/// of both whose drop of a comment-led statement then lands on the
/// import the comment reads over, or keeps the row the comment leads.
#[derive(Debug)]
pub(crate) struct Folds {
    bands: Option<BandConstants>,
    reflow: Option<ReflowImports>,
}

impl Folds {
    pub(crate) fn from_config(config: &Config) -> Self {
        Self {
            bands: config.band_forecast(),
            reflow: config
                .rules
                .reflow_imports
                .enabled
                .then(|| ReflowImports::from_config(config)),
        }
    }

    /// `band-constants` as this pipeline runs it, `None` when the rule
    /// is off.
    pub(crate) fn bands(&self) -> Option<&BandConstants> {
        self.bands.as_ref()
    }

    /// The module-body slot whose import the drop of `slot` lands on,
    /// per [`fold_landing`], `None` when no later rule carries the
    /// comment onto a sibling that `survives` the drops.
    pub(crate) fn landing(
        &self,
        source: &Source,
        slot: usize,
        survives: impl Fn(usize) -> bool,
    ) -> Option<usize> {
        let body = &source.ast().body;
        let runs = MergeRuns::of(
            self.bands.as_ref(),
            source,
            body,
            source.module_range(),
            |_| true,
        );
        fold_landing(
            source,
            body,
            &runs.runs,
            &runs.heads,
            self.reflow.as_ref().is_some_and(|rule| rule.merge_members),
            slot,
            survives,
        )
    }

    /// One fix group per statement of `drops` that `rule` prunes, a
    /// comment-led statement losing every alias landing on the import
    /// this forecast names, or keeping the aliases of the row
    /// `reflow-imports` opens it on where nothing takes its line.
    pub(crate) fn prune(
        &self,
        source: &Source,
        drops: &[Dropping],
        rule: RuleId,
    ) -> Vec<Vec<Edit>> {
        prune_import_statements(
            source,
            &source.ast().body,
            drops,
            rule,
            |slot, survives| self.landing(source, slot, survives),
            |slot| self.reflow.as_ref()?.opening_row(source, slot),
        )
    }
}

/// The runs a body's merges gather within, beside the member blocks a
/// comment between two members is read against, built on first use
/// through [`Self::blocks`]. `banded` marks runs that are the bands
/// `band-constants` sorts, `carries` then holding every comment the
/// banding moves between members.
pub(super) struct MergeRuns {
    pub(super) banded: bool,
    blocks: OnceCell<Vec<TextRange>>,
    pub(super) carries: Vec<Carry>,
    /// The slot heading each band once `group-imports` has run beside the
    /// slot its sort seats first, in step with `runs` and empty where the
    /// runs are the imports as written.
    pub(super) heads: Vec<(usize, usize)>,
    /// The body indices in the order the banding seats them, empty where
    /// the runs are the imports as written.
    pub(super) order: Vec<usize>,
    pub(super) runs: Vec<Vec<usize>>,
    /// The seat the banding gives each slot of the body, empty where the
    /// runs are the imports as written.
    seats: Vec<usize>,
}

impl MergeRuns {
    /// The import runs of `body` as written, or the bands `bands`
    /// forecasts once it hoists the constants between two runs and
    /// sorts each. The forecast runs where `seek` reports the written
    /// runs need it or where a module repeats across them.
    pub(super) fn of(
        bands: Option<&BandConstants>,
        source: &Source,
        body: &[Stmt],
        outer: TextRange,
        seek: impl FnOnce(&[Vec<usize>]) -> bool,
    ) -> Self {
        let runs = import_runs(body);
        let joined = bands
            .filter(|_| seek(&runs) || repeats_across(source, body, &runs))
            .and_then(|rule| rule.forecast(source, body, outer, rule.annotations(source)));
        match joined {
            Some(Bands {
                blocks,
                carries,
                imports,
                order,
            }) => {
                let (runs, heads) = imports
                    .into_iter()
                    .map(|band| (band.slots, (band.head, band.sorted_head)))
                    .unzip();
                let seats = slot_positions(&order);
                Self {
                    banded: true,
                    blocks: OnceCell::from(blocks),
                    carries,
                    heads,
                    order,
                    runs,
                    seats,
                }
            }
            None => Self {
                banded: false,
                blocks: OnceCell::new(),
                carries: Vec::new(),
                heads: Vec::new(),
                order: Vec::new(),
                runs,
                seats: Vec::new(),
            },
        }
    }

    /// The member blocks of `body` through the statement after its
    /// last import, every slot the runs and the gaps between them
    /// read, built on first use.
    pub(super) fn blocks(&self, source: &Source, body: &[Stmt], outer: TextRange) -> &[TextRange] {
        self.blocks.get_or_init(|| {
            let reach = self
                .runs
                .iter()
                .flatten()
                .max()
                .map_or(0, |&last| (last + 2).min(body.len()));
            member_blocks(source, &body[..reach], outer)
        })
    }

    /// True when the banding seats `slot` between `above` and `below`,
    /// which then stay apart, and false for runs read as written.
    pub(super) fn parts(&self, slot: usize, [above, below]: [usize; 2]) -> bool {
        self.seats
            .get(slot)
            .is_some_and(|&seat| (seat > self.seats[above]) != (seat > self.seats[below]))
    }
}

/// True when a comment sits within or beside one of `runs`, from the
/// end of the statement before the run to the start of the one after
/// it, the reach a banding carries a comment across.
pub(super) fn comments_beside(
    source: &Source,
    body: &[Stmt],
    outer: TextRange,
    runs: &[Vec<usize>],
) -> bool {
    runs.iter().any(|run| {
        let (first, last) = (run[0], run[run.len() - 1]);
        let lower = first
            .checked_sub(1)
            .map_or(outer.start(), |prev| body[prev].end());
        let upper = body.get(last + 1).map_or(outer.end(), Ranged::start);
        source.intersects_comment(TextRange::new(lower, upper))
    })
}

/// Slot groups of two or more mergeable `from`-imports sharing one
/// module within one of `runs`, each group spanning one notebook cell
/// and gathering cleanly per [`gathers_cleanly`]. Under `keeps_order` a
/// group holds consecutive slots alone, since a gather across another
/// statement moves a member above it.
pub(super) fn module_groups(
    source: &Source,
    body: &[Stmt],
    outer: TextRange,
    runs: &MergeRuns,
    keeps_order: bool,
) -> Vec<Vec<usize>> {
    let mut groups = Vec::new();
    for run in &runs.runs {
        let mut by_module: Vec<(ModuleKey, Vec<usize>)> = Vec::new();
        for &slot in run {
            let Some(node) = body[slot]
                .as_import_from_stmt()
                .filter(|n| mergeable(source, n))
            else {
                continue;
            };
            let key = module_key(node);
            match by_module.iter_mut().find(|(seen, _)| *seen == key) {
                Some((_, slots)) => slots.push(slot),
                None => by_module.push((key, vec![slot])),
            }
        }
        groups.extend(
            by_module
                .into_iter()
                .map(|(_, slots)| slots)
                .filter(|slots| !keeps_order || slots.windows(2).all(|pair| pair[1] == pair[0] + 1))
                .filter(|slots| gathers_cleanly(source, body, outer, slots, runs)),
        );
    }
    groups
}

/// True when the members at `slots` fold into one statement without
/// disturbing their surroundings, being two or more statements of one
/// notebook cell whose span from first to last carries no comment
/// outside the block of a statement between them, which stays in place
/// while the gather clears the member lines.
fn gathers_cleanly(
    source: &Source,
    body: &[Stmt],
    outer: TextRange,
    slots: &[usize],
    runs: &MergeRuns,
) -> bool {
    let [first, .., last] = slots else {
        return false;
    };
    let reach = TextRange::new(body[*first].start(), body[*last].end());
    if !source.same_cell(reach.start(), reach.end()) {
        return false;
    }
    let span = source.full_lines_within_cell(reach);
    let comments = source.comment_ranges().comments_in_range(span);
    if comments.is_empty() {
        return true;
    }
    let blocks = runs.blocks(source, body, outer);
    comments_held_by(
        source,
        span,
        blocks,
        (*first + 1..*last).filter(|slot| !slots.contains(slot)),
    )
}

/// True when `node` can join a merged roster, being a single-line
/// `from`-import holding its line alone and binding no star member.
fn mergeable(source: &Source, node: &StmtImportFrom) -> bool {
    own_line_indent(source, node).is_some()
        && stands_alone(source, node.range())
        && !node.names.iter().any(is_star)
}

/// True when a mergeable `from`-import's module recurs in a second run
/// of `runs`, the one shape a hoist between the runs would gather.
fn repeats_across(source: &Source, body: &[Stmt], runs: &[Vec<usize>]) -> bool {
    let mut seen: FxHashMap<ModuleKey, usize> = FxHashMap::default();
    runs.iter().enumerate().any(|(index, run)| {
        run.iter()
            .filter_map(|&slot| body[slot].as_import_from_stmt())
            .filter(|node| mergeable(source, node))
            .any(|node| *seen.entry(module_key(node)).or_insert(index) != index)
    })
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;
    use crate::testing::{notebook, parse};

    #[rstest]
    #[case("import a\nimport b\nx = 1\n", false)]
    #[case("# heads the run\nimport a\nimport b\nx = 1\n", true)]
    #[case("import a\n# between\nimport b\n", true)]
    #[case("x = 1  # trailing\nimport a\n", true)]
    fn comments_beside_reads_the_reach_a_carry_crosses(#[case] src: &str, #[case] expected: bool) {
        let source = parse(src);
        let body = &source.ast().body;
        let runs = import_runs(body);

        assert_eq!(
            comments_beside(&source, body, source.module_range(), &runs),
            expected,
        );
    }

    #[test]
    fn module_groups_decline_a_gather_across_a_cell_wall() {
        let source = notebook(&["from pkg import a\n", "from pkg import b\n"]);
        let body = &source.ast().body;
        let runs = MergeRuns::of(None, &source, body, source.module_range(), |_| true);

        assert!(module_groups(&source, body, source.module_range(), &runs, false).is_empty());
    }

    #[test]
    fn module_groups_gather_two_statements_of_one_module() {
        let source = parse("from pkg import a\nfrom pkg import b\n");
        let body = &source.ast().body;
        let runs = MergeRuns::of(None, &source, body, source.module_range(), |_| true);

        assert_eq!(
            module_groups(&source, body, source.module_range(), &runs, false),
            [vec![0, 1]],
        );
    }

    #[rstest]
    #[case("from pkg import a\nfrom pkg import b\n", false, vec![vec![0, 1]])]
    #[case("from pkg import a\nfrom pkg import b\n", true, vec![vec![0, 1]])]
    #[case("from pkg import a\nimport sys\nfrom pkg import b\n", false, vec![vec![0, 2]])]
    #[case("from pkg import a\nimport sys\nfrom pkg import b\n", true, vec![])]
    fn module_groups_gather_across_a_statement_unless_order_is_kept(
        #[case] src: &str,
        #[case] keeps_order: bool,
        #[case] expected: Vec<Vec<usize>>,
    ) {
        let source = parse(src);
        let body = &source.ast().body;
        let runs = MergeRuns::of(None, &source, body, source.module_range(), |_| true);

        assert_eq!(
            module_groups(&source, body, source.module_range(), &runs, keeps_order),
            expected,
        );
    }
}
