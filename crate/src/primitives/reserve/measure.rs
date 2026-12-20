//! Measures each reserved value the way the layout rules read it before
//! they join it onto one row or break it open, so a statement run cuts
//! where those rules end it, beside the seatings and the `align-colons`
//! settings its runs form under.

use std::cell::{OnceCell, RefCell};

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
    /// Multiline widths measured while grouping adjacent statements,
    /// relative to the start of the value so either alignment can reuse them.
    multiline: RefCell<FxHashMap<TextSize, Option<aligner::Breakable>>>,
    one_row_base: one_row::Settings<'static>,
    padding: &'m [Edit],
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
            multiline: RefCell::default(),
            one_row_base,
            padding,
            rewrites,
            sorts,
            source,
            targets: OnceCell::new(),
        }
    }

    /// Measures the joined code and opening bracket widths from the
    /// start of a multiline value. Only the value's own bracket qualifies.
    fn breakable(
        &self,
        expr: &Expr,
        parent: AnyNodeRef,
        range: TextRange,
    ) -> Option<aligner::Breakable> {
        let one_row = self.one_row_base.forecasting(self.rewrites);
        let opener = opener_width(self.source, &one_row, expr, range.start(), range)?;
        Some(aligner::Breakable {
            code: self.one_row_width(expr, parent, range)? + self.tail(range.end()),
            opener,
        })
    }

    fn one_row(&self) -> one_row::Settings<'_> {
        let targets = self.targets.get_or_init(|| module_call_params(self.source));
        self.one_row_base
            .against(targets)
            .forecasting(self.rewrites)
    }

    /// The width a layout rule joins a fractured call or collection
    /// back to on one row, or `None` where it stays open.
    fn one_row_width(&self, expr: &Expr, parent: AnyNodeRef, range: TextRange) -> Option<usize> {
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

    /// The first bracket that can open a single-line value and whether
    /// it belongs to an expression inside that value.
    fn opener(&self, expr: &Expr, range: TextRange) -> Option<(usize, bool)> {
        let one_row = self.one_row_base.forecasting(self.rewrites);
        let mut first = None;
        any_over_expr_within(expr, Interpolations::Skip, |inner| {
            if let Some(width) = opener_width(self.source, &one_row, inner, range.start(), range)
                && first.is_none_or(|(best, _)| width < best)
            {
                first = Some((width, !std::ptr::eq(inner, expr)));
            }
            false
        });
        first
    }

    /// Measures the width the code past `end` takes on its row once the
    /// padding settles, a trailing comment closing the measure.
    fn tail(&self, end: TextSize) -> usize {
        settled_row_tail(self.source, self.padding, end)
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

    /// Reports whether `stmt` spans rows only through a value a layout rule
    /// joins onto one row or breaks open, the choice
    /// [`aligner::breaking_columns`] makes. Caches the measurement for
    /// both the colon and equals runs.
    pub(super) fn joins(&self, stmt: &Stmt) -> bool {
        assigned_value(stmt).is_some_and(|value| {
            self.source.contains_line_break(value.range())
                && self
                    .multiline
                    .borrow_mut()
                    .entry(value.start())
                    .or_insert_with(|| {
                        let range = self.source.paren_aware_range(value.into(), stmt.into());
                        self.breakable(value, stmt.into(), range)
                    })
                    .is_some()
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
    ) -> aligner::Layout {
        let range = self.source.paren_aware_range(expr.into(), parent);
        if !self.source.contains_line_break(range) {
            let code = column
                + settled_slice_width(self.source, self.padding, range)
                + self.tail(range.end());
            if !can_overflow(code) {
                return aligner::Layout::default();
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
            return aligner::Layout {
                breakable,
                joined: None,
            };
        }
        let measured = self.multiline.borrow().get(&expr.start()).copied();
        if let Some(mut row) = measured.unwrap_or_else(|| self.breakable(expr, parent, range)) {
            row.code += column;
            row.opener += column;
            return aligner::Layout {
                breakable: Some((row, false)),
                joined: Some(row.code),
            };
        }
        let tail = self.source.row_tail_width(range.end());
        let joined = self
            .one_row()
            .rejoined(self.source, expr, parent, column, tail)
            .map(|form| column + display_width(&form) + tail);
        aligner::Layout {
            breakable: None,
            joined,
        }
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use crate::{
        config::Config,
        primitives::aligner,
        testing::{first_value, parse},
    };

    /// Measures the first statement of `src` with its value at column 4.
    fn statement_layout(src: &str, can_overflow: impl FnOnce(usize) -> bool) -> aligner::Layout {
        let source = parse(src);
        let stmt = &source.ast().body[0];
        Config::default()
            .equals_reservations()
            .measured(&source, |measure| {
                measure.statement_layout(first_value(&source), stmt.into(), 4, can_overflow)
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
        let layout = statement_layout(src, |_| true);
        let widths = layout
            .breakable
            .map(|(row, inside)| (row.code, row.opener, inside));
        assert_eq!(widths, expected);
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

    #[test]
    fn statement_layout_skips_the_opener_when_a_single_line_call_fits() {
        let layout = |cap| statement_layout("x = frob(a, b)\n", |code| code > cap);
        let fits = layout(14);
        assert!(fits.joined.is_none());
        assert!(fits.breakable.is_none());
        assert!(layout(13).breakable.is_some());
    }
}
