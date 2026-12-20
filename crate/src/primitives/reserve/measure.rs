//! Measures each reserved value the way the layout rules read it before
//! they join it onto one row or break it open, so a statement run cuts
//! where those rules end it, beside the seatings and the `align-colons`
//! settings its runs form under.

use std::cell::OnceCell;

use ruff_diagnostics::Edit;
use ruff_python_ast::{AnyNodeRef, Expr, Stmt};
use ruff_text_size::{Ranged, TextRange, TextSize};
use rustc_hash::FxHashMap;

use super::visit::Run;
use crate::{
    primitives::{
        aligner,
        binding::assigned_value,
        call_keywords::{CallTargets, module_call_params},
        inline::{display_width, settled_row_tail, settled_slice_width},
        layout::{is_fractured, opener_width},
        one_row,
        orderer::Seatings,
        scope::BodyScope,
        walk::{Interpolations, any_over_expr_within},
    },
    rules::{alphabetize_siblings::AlphabetizeSiblings, band_constants::BandConstants},
    source::Source,
};

/// The terms a reservation measures each value under over one source,
/// lazily building the call-target map and each reorder rule's seatings
/// on the first read of a scope or value that consults them.
pub(super) struct Measure<'src, 'm> {
    band_seatings: OnceCell<Seatings>,
    bands: Option<&'m BandConstants>,
    class_seatings: OnceCell<Seatings>,
    pub(super) colons: Option<aligner::Settings>,
    one_row_base: one_row::Settings<'static>,
    pub(super) padding: &'m [Edit],
    rewrites: &'m [Edit],
    sorts: Option<&'m AlphabetizeSiblings>,
    pub(super) source: &'src Source,
    targets: OnceCell<CallTargets<'src>>,
}

impl<'src, 'm> Measure<'src, 'm> {
    pub(super) fn new(
        source: &'src Source,
        colons: Option<aligner::Settings>,
        one_row_base: one_row::Settings<'static>,
        rewrites: &'m [Edit],
        padding: &'m [Edit],
        bands: Option<&'m BandConstants>,
        sorts: Option<&'m AlphabetizeSiblings>,
    ) -> Self {
        Self {
            band_seatings: OnceCell::new(),
            bands,
            class_seatings: OnceCell::new(),
            colons,
            one_row_base,
            padding,
            rewrites,
            sorts,
            source,
            targets: OnceCell::new(),
        }
    }

    fn one_row(&self) -> one_row::Settings<'_> {
        let targets = self.targets.get_or_init(|| module_call_params(self.source));
        self.one_row_base
            .against(targets)
            .forecasting(self.rewrites)
    }
    /// Measures the width `expr` over `range` settles to on one row, its
    /// written width where it holds one row already and otherwise the width
    /// of the form a layout rule joins it back to. That form is a fractured
    /// call no count trigger explodes, rejoined through its one-row argument
    /// list, or a collection whose joined form fits the budget, and any other
    /// value spanning rows returns `None`.
    fn one_row_width(&self, expr: &Expr, parent: AnyNodeRef, range: TextRange) -> Option<usize> {
        if !self.source.contains_line_break(range) {
            return Some(settled_slice_width(self.source, self.padding, range));
        }
        let one_row = self.one_row();
        let Expr::Call(call) = expr else {
            let form = one_row.rejoined(self.source, expr, parent, 0, self.tail(range.end()))?;
            return Some(one_row.text_width(self.source, self.padding, &form, range));
        };
        let arguments = &call.arguments;
        let callee = TextRange::new(range.start(), arguments.start());
        if self.source.contains_line_break(callee)
            || !is_fractured(self.source, arguments.range())
            || one_row.count_explodes(self.source, call)
        {
            return None;
        }
        let form = one_row.arguments_form(self.source, arguments)?;
        Some(
            settled_slice_width(self.source, self.padding, callee)
                + one_row.text_width(self.source, self.padding, &form, arguments.range()),
        )
    }

    /// Measures the width from the start of `range`, the span of `expr`,
    /// through the bracket a layout rule breaks the value open at, per
    /// [`opener_width`], beside whether that bracket sits inside the value
    /// rather than opening it. A value on one row reads the first such
    /// bracket in source order anywhere in it, and a value spanning rows
    /// reads its own bracket alone.
    fn opener(&self, expr: &Expr, range: TextRange) -> Option<(usize, bool)> {
        let one_row = self.one_row_base.forecasting(self.rewrites);
        let opens = |inner: &Expr| opener_width(self.source, &one_row, inner, range.start(), range);
        if self.source.contains_line_break(range) {
            return opens(expr).map(|width| (width, false));
        }
        let mut first: Option<usize> = None;
        any_over_expr_within(expr, Interpolations::Skip, |inner| {
            first = first.into_iter().chain(opens(inner)).min();
            false
        });
        let width = first?;
        Some((width, opens(expr) != Some(width)))
    }

    /// Measures the width the code past `end` takes on its row once the
    /// padding settles, a trailing comment closing the measure.
    fn tail(&self, end: TextSize) -> usize {
        settled_row_tail(self.source, self.padding, end)
    }

    /// Measures [`Self::breakable`] over a precomputed `range`.
    fn breakable_in(
        &self,
        expr: &Expr,
        parent: AnyNodeRef,
        range: TextRange,
        column: usize,
    ) -> Option<(aligner::Breakable, bool)> {
        let (opener, inside) = self.opener(expr, range)?;
        let row = aligner::Breakable {
            code: column + self.one_row_width(expr, parent, range)? + self.tail(range.end()),
            opener: column + opener,
        };
        Some((row, inside))
    }

    /// Measures the widths a statement row whose value `expr` opens at
    /// `column` reaches on one row and broken open at the bracket
    /// [`Self::opener`] finds, beside whether that bracket sits inside the
    /// value, returning `None` where no layout rule breaks `expr` open or,
    /// for a value spanning rows, joins it back onto one row.
    pub(super) fn breakable(
        &self,
        expr: &Expr,
        parent: AnyNodeRef,
        column: usize,
    ) -> Option<(aligner::Breakable, bool)> {
        let range = self.source.paren_aware_range(expr.into(), parent);
        self.breakable_in(expr, parent, range, column)
    }

    /// Computes the shift `align-colons` gives each annotated row of `runs`,
    /// keyed by the row's line start and empty where that rule is off, each
    /// row held where its colon run continues below it. Across each run that
    /// aligns, a row shifts by the padding its `:` takes past its name and the
    /// one space its post-colon gap settles to, less those two gaps as
    /// written.
    pub(super) fn colon_shifts(
        &self,
        runs: &[Run],
        widenings: &aligner::Widenings,
    ) -> FxHashMap<TextSize, aligner::Statement> {
        let Some(settings) = self.colons else {
            return FxHashMap::default();
        };
        let written = |gap: TextRange| display_width(self.source.slice(gap)).cast_signed();
        runs.iter()
            .filter(|run| aligner::is_alignment_candidate(&run.members))
            .flat_map(|run| {
                let columns =
                    aligner::operator_columns(self.source, &run.members, settings, widenings, &[]);
                let last = run.members.len() - 1;
                run.members
                    .iter()
                    .zip(columns)
                    .enumerate()
                    .map(move |(index, (member, column))| {
                        let padding =
                            (column - member.baseline - member.settled_width).cast_signed();
                        let value_gap = member
                            .rewritten_value_gap(self.source)
                            .map_or(0, |gap| 1 - written(gap));
                        (
                            member.line_start,
                            aligner::Statement {
                                breaks: None,
                                holds: index < last,
                                shift: padding - written(member.gap) + value_gap,
                            },
                        )
                    })
            })
            .collect()
    }

    /// Measures the width the row of `expr` reaches at `column` once a layout
    /// rule joins a value spanning rows onto it, returning `None` for a value
    /// on one row or one no rule joins.
    pub(super) fn joined(&self, expr: &Expr, parent: AnyNodeRef, column: usize) -> Option<usize> {
        let range = self.source.paren_aware_range(expr.into(), parent);
        if !self.source.contains_line_break(range) {
            return None;
        }
        let tail = self.source.row_tail_width(range.end());
        let form = self
            .one_row()
            .rejoined(self.source, expr, parent, column, tail)?;
        Some(column + display_width(&form) + tail)
    }

    /// Computes a statement row's joined width and breakable layout in
    /// one pass, skipping [`Self::opener`] on single-line values when
    /// `can_overflow(code)` reports the row stays within the line cap at
    /// the run's widest padding.
    pub(super) fn statement_layout(
        &self,
        expr: &Expr,
        parent: AnyNodeRef,
        column: usize,
        can_overflow: impl FnOnce(usize) -> bool,
    ) -> (Option<usize>, Option<(aligner::Breakable, bool)>) {
        let range = self.source.paren_aware_range(expr.into(), parent);
        if !self.source.contains_line_break(range) {
            let code = column
                + settled_slice_width(self.source, self.padding, range)
                + self.tail(range.end());
            if !can_overflow(code) {
                return (None, None);
            }
            let breakable = self.opener(expr, range).map(|(opener, inside)| {
                (
                    aligner::Breakable {
                        code,
                        opener: column + opener,
                    },
                    inside,
                )
            });
            return (None, breakable);
        }
        if let Some((row, inside)) = self.breakable_in(expr, parent, range, column) {
            return (Some(row.code), Some((row, inside)));
        }
        let tail = self.source.row_tail_width(range.end());
        let joined = self
            .one_row()
            .rejoined(self.source, expr, parent, column, tail)
            .map(|form| column + display_width(&form) + tail);
        (joined, None)
    }

    /// Reports whether `stmt` spans rows only through a value a layout rule
    /// joins onto one row or breaks open, the choice
    /// [`aligner::breaking_columns`] makes.
    pub(super) fn joins(&self, stmt: &Stmt) -> bool {
        assigned_value(stmt).is_some_and(|value| {
            self.source.contains_line_break(value.range())
                && self.breakable(value, stmt.into(), 0).is_some()
        })
    }

    /// Looks up the rows a reorder rule seats `body` in within `scope`,
    /// returning `None` where every rule leaves it as written. Function
    /// bodies never take a reorder seating, module-scope bodies read
    /// `band-constants`, and class-scope bodies read `alphabetize-siblings`.
    pub(super) fn seating(&self, body: &[Stmt], scope: BodyScope) -> Option<&[(usize, bool)]> {
        let first = body.first()?;
        let seatings = match scope {
            BodyScope::Function => return None,
            BodyScope::Module => {
                let bands = self.bands?;
                self.band_seatings
                    .get_or_init(|| bands.seatings(self.source))
            }
            BodyScope::Class => {
                let sorts = self.sorts?;
                self.class_seatings
                    .get_or_init(|| sorts.seatings(self.source))
            }
        };
        seatings.get(&first.start()).map(Vec::as_slice)
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use crate::{
        config::Config,
        testing::{first_value, parse},
    };

    /// Returns the widths [`Measure::breakable`] measures for the first
    /// statement of `src` under the default configuration, its value opening
    /// at column 4, beside whether its bracket sits inside the value.
    fn breakable(src: &str) -> Option<(usize, usize, bool)> {
        let source = parse(src);
        let stmt = &source.ast().body[0];
        Config::default()
            .equals_reservations()
            .measured(&source, |measure| {
                measure
                    .breakable(first_value(&source), stmt.into(), 4)
                    .map(|(row, inside)| (row.code, row.opener, inside))
            })
    }

    #[rstest]
    #[case::one_row_call("x = frob(a, b)\n", Some((14, 9, false)))]
    #[case::fractured_call("x = frob(a,\n         b)\n", Some((14, 9, false)))]
    #[case::fractured_list("x = [a,\n     b]\n", Some((10, 5, false)))]
    #[case::call_on_a_call("x = frob(a)(b)\n", Some((14, 9, true)))]
    #[case::inner_call("x = frob(a, b).match\n", Some((20, 9, true)))]
    #[case::interpolated_call("x = f\"{frob(a, b)}\"\n", None)]
    #[case::column_shaped_call("x = frob(\n    a,\n    b\n)\n", None)]
    #[case::trailing_comment("x = frob(a, b)  # note\n", Some((14, 9, false)))]
    #[case::name("x = value\n", None)]
    fn breakable_reads_a_row_on_one_line_and_broken_open(
        #[case] src: &str,
        #[case] expected: Option<(usize, usize, bool)>,
    ) {
        assert_eq!(breakable(src), expected);
    }

    #[rstest]
    #[case::fractured_call("x = frob(a,\n         b)\n", true)]
    #[case::column_shaped_call("x = frob(\n    a,\n    b\n)\n", false)]
    #[case::one_row_call("x = frob(a, b)\n", false)]
    #[case::bare_expression("frob(a,\n     b)\n", false)]
    fn joins_names_a_statement_spanning_rows_through_a_breakable_value(
        #[case] src: &str,
        #[case] expected: bool,
    ) {
        let source = parse(src);
        let joins = Config::default()
            .equals_reservations()
            .measured(&source, |measure| measure.joins(&source.ast().body[0]));
        assert_eq!(joins, expected);
    }
}
