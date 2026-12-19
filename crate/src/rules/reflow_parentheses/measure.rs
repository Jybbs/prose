//! Where a reflow lands: whether a fold fits the budget, whether the
//! row a pair sits on overflows it, the column a pair reaches once the
//! pass's earlier edits apply and the padding, alignment, and later
//! shortening rules settle its row, and the spans an in-place shed
//! removes.

use std::iter::successors;

use memchr::memchr;
use ruff_diagnostics::Edit;
use ruff_python_ast::{Expr, token::TokenKind};
use ruff_python_trivia::PythonWhitespace;
use ruff_source_file::LineRanges;
use ruff_text_size::{Ranged, TextLen, TextRange, TextSize};

use super::{
    Shedder,
    plan::{Candidate, shed_columns},
};
use crate::{
    primitives::{
        comparison::narrowing_edits_within,
        edit::{apply_inline_edits, insert_edit},
        fracture::outermost,
        inline::{
            display_width, run_closes_to_a_space, settled_head_column, settled_slice_width,
            settled_width, soft_wrap_runs, spans_rows,
        },
        layout::{is_layoutable, item_indent},
        reserve::Table,
        slots::starting_within,
        splice::edits_preserve_tree,
        tokens::{is_closer, is_opener, string_run_breaks, tokens_within},
        walk::{Interpolations, any_over_expr_within, filter_map_within_expr},
    },
    source::Source,
};

impl Shedder<'_, '_, '_> {
    /// True where `candidate`'s joined row crosses the budget and a break
    /// owns its shape, read for a pair later on the row of the candidate
    /// under test.
    fn breaks(&self, candidate: &Candidate, candidates: &[Candidate]) -> bool {
        if let Some(&breaks) = self.breaks.borrow().get(&candidate.pair) {
            return breaks;
        }
        let breaks = self.may_break(candidate, candidates)
            && self.overflows(candidate, candidates)
            && self.broken_form(candidate, candidates).is_some();
        self.breaks.borrow_mut().insert(candidate.pair, breaks);
        breaks
    }

    /// The column `offset` reaches once the edits emitted so far apply
    /// and the padding and alignment rules settle its row, measured from
    /// the enclosing logical line.
    fn column_at(&self, offset: TextSize) -> usize {
        self.column_through(self.source.logical_line_start(offset))
    }

    /// The column the text through `range` reaches once the edits
    /// emitted so far apply and the padding table settles the row it
    /// closes on, `range` opening at the row or the logical line the
    /// measure reads from. Text those edits leave on a row starts from
    /// the column `align-equals` shifts that row to, read at the
    /// [`Self::landing`] of `range`'s end.
    fn column_through(&self, range: TextRange) -> usize {
        let placed = apply_inline_edits(self.source, range, &self.edits);
        let column = settled_head_column(self.source, self.padding(), &placed, range.end(), 0);
        let landing = self.landing(range.end());
        if memchr(
            b'=',
            self.source
                .slice(self.source.logical_line_start(landing))
                .as_bytes(),
        )
        .is_none()
        {
            return column;
        }
        self.reservations
            .table()
            .column_under(self.source, &self.edits, landing, column)
    }

    /// True where an edit emitted earlier in this pass touches the
    /// logical line prefix ending at `offset`.
    fn has_edits_before(&self, offset: TextSize) -> bool {
        if self.edits.is_empty() {
            return false;
        }
        let line_start = self.source.logical_line_start(offset).start();
        let at = self.edits.partition_point(|edit| edit.end() <= line_start);
        self.edits.get(at).is_some_and(|edit| edit.start() < offset)
    }

    /// The text `candidate`'s fold leaves its interior as: its
    /// [`fold_edits`] and [`narrowing_edits_within`], with each pair
    /// inside it taking its [`Candidate::collapsed_removals`], the edits
    /// [`Self::shed`] makes inside an open fold. `None` where a break
    /// inside the interior sits within a bracket other than an empty or
    /// fractured argument list `reflow-calls` closes or a pair carrying a
    /// candidate, whose joining a later rule decides.
    fn folded_form(&self, candidate: &Candidate, candidates: &[Candidate]) -> Option<String> {
        let inner = candidate.inner;
        let nested: Vec<&Candidate> =
            starting_within(candidates, inner, |other| other.pair.start())
                .filter(|other| inner.contains_range(other.pair))
                .collect();
        let closes = self.rule.one_row.closes();
        let mut arguments = filter_map_within_expr(candidate.expr, Interpolations::Skip, |expr| {
            expr.as_call_expr()
                .filter(|call| closes && call.arguments.is_empty())
                .map(|call| call.arguments.start())
        });
        arguments.extend(
            self.one_row()
                .joins(self.source, candidate.expr)
                .ranges()
                .map(|range| range.start()),
        );
        let mut open = Vec::new();
        let joinable = tokens_within(self.source, inner).all(|token| {
            if is_opener(token.kind()) {
                open.push(token.start());
            } else if is_closer(token.kind()) {
                open.pop();
            }
            token.kind() != TokenKind::NonLogicalNewline
                || open.last().is_some_and(|&opener| {
                    arguments.contains(&opener)
                        || nested.iter().any(|other| other.opening().contains(opener))
                })
        });
        if !joinable {
            return None;
        }
        let mut edits = fold_edits(self.source, inner);
        edits.extend(narrowing_edits_within(
            self.source,
            candidate.expr,
            self.padding(),
        ));
        edits.extend(
            nested
                .into_iter()
                .flat_map(|other| other.collapsed_removals(self.source)),
        );
        Some(apply_inline_edits(self.source, inner, &outermost(edits)).into_owned())
    }

    /// The columns `candidate`'s joined interior takes, widened by the
    /// spaces its own flush sides keep and narrowed by the columns the
    /// padding table takes off it, the columns each nested candidate
    /// sheds alongside it, and the columns its fold's
    /// [`narrowing_edits_within`] take off it. `None` for an interior no
    /// fold joins.
    fn joined_width(&self, candidate: &Candidate, candidates: &[Candidate]) -> Option<usize> {
        let Some(bare) = candidate.bare.as_ref() else {
            let expr = candidate.expr;
            if !matches!(expr, Expr::Call(_)) {
                return None;
            }
            let padding = self.padding();
            let settled = |form: &str| {
                settled_width(
                    self.source,
                    padding,
                    candidate.inner,
                    display_width(form) + candidate.flush.spaces(),
                )
            };
            let one_row = self.one_row();
            let condensed = self
                .rule
                .one_row
                .closes()
                .then(|| one_row.condensed(self.source, expr, expr.into()))
                .flatten();
            return match condensed {
                Some(form) => Some(settled(&form) - shed_columns(candidate.inner, candidates)),
                None if !one_row.reopens(self.source, expr) => self
                    .folded_form(candidate, candidates)
                    .filter(|form| !spans_rows(form))
                    .map(|form| settled(&form)),
                None => None,
            };
        };
        let padding = self.padding();
        let narrowed: usize = if candidate.sheds {
            narrowing_edits_within(self.source, candidate.expr, padding)
                .iter()
                .map(|edit| edit.range().len().to_usize() - 1)
                .sum()
        } else {
            0
        };
        Some(
            settled_width(
                self.source,
                padding,
                candidate.inner,
                display_width(bare) + candidate.flush.spaces(),
            ) - shed_columns(candidate.inner, candidates)
                - narrowed,
        )
    }

    /// The column `offset` reaches once the edits emitted so far apply
    /// and `reflow-calls` takes its turn on the row. Each outermost
    /// call ending ahead of `offset` on that row explodes while the row
    /// through `offset` still overflows the budget, dropping its closer
    /// to the row's indent and the text after it along with it.
    pub(super) fn shifted_column(&self, offset: TextSize) -> usize {
        let column = self.column_at(offset);
        if column < self.code_line_length {
            return column;
        }
        let row_start = self.source.text().line_start(offset);
        let placed = |to: TextSize| self.column_through(TextRange::new(row_start, to));
        let indent = self.source.line_indent_width(offset);
        let mut shift = 0;
        let row = placed(offset);
        for call in self
            .calls()
            .iter()
            .filter(|call| row_start <= call.start() && call.end() <= offset)
        {
            if row.saturating_sub(shift) < self.code_line_length {
                break;
            }
            shift = placed(call.end()).saturating_sub(indent + 1);
        }
        column.saturating_sub(shift)
    }

    /// The offset on the source row that `offset` lands on once the edits
    /// emitted so far apply: the start of each edit joining the break
    /// ahead of its row, followed back row by row, else `offset` itself.
    fn landing(&self, offset: TextSize) -> TextSize {
        successors(Some(offset), |&at| {
            let row = self.source.text().line_start(at);
            self.edits
                .iter()
                .find(|edit| {
                    edit.start() < row
                        && row <= edit.end()
                        && !edit.content().is_some_and(|text| text.contains('\n'))
                })
                .map(Ranged::start)
        })
        .last()
        .unwrap_or(offset)
    }

    /// The columns `pair`'s own row carries past its closing paren once
    /// the padding table settles it, narrowed by the parentheses
    /// this pass sheds along that stretch. The measure closes at the
    /// opening paren of the first later pair on the row that breaks, and
    /// otherwise runs on through a fractured argument list the row ends
    /// inside, read as `reflow-calls` joins it, or through the outermost
    /// construct opening on the row that `reflow-collections` rejoins, read
    /// as its one-row form, to the end of the row its closing paren sits on.
    fn tail_width(&self, pair: TextRange, candidates: &[Candidate]) -> usize {
        let mut tail = self.source.row_tail(pair.end());
        let mut width = None;
        if let Some(later) = starting_within(candidates, tail, |other| other.pair.start())
            .find(|later| self.breaks(later, candidates))
        {
            tail = TextRange::new(tail.start(), later.pair.start() + TextSize::of('('));
        } else if let Some(outer) = candidates
            .iter()
            .find(|outer| outer.inner.contains_range(pair))
        {
            let joins = self.one_row().joins(self.source, outer.expr);
            if let Some(range) = joins.ranges().find(|range| range.contains(tail.end())) {
                tail = tail.cover(self.source.row_tail(range.end()));
                width = Some(display_width(joins.settled(self.source, tail).trim_end()));
            } else if let Some((range, form)) = self.rejoined_within(outer.expr, tail) {
                let head = TextRange::new(tail.start(), range.start());
                let rest = self.source.row_tail(range.end());
                let row = [self.source.slice(head), &form, self.source.slice(rest)].concat();
                tail = tail.cover(rest);
                width = Some(display_width(row.trim_end()));
            }
        }
        settled_width(
            self.source,
            self.padding(),
            tail,
            width.unwrap_or_else(|| self.source.tail_width(tail)),
        )
        .saturating_sub(shed_columns(tail, candidates))
    }

    /// The span and one-row form of the outermost construct inside `expr`
    /// that opens within `tail` and spans past its end, where
    /// `reflow-collections` rejoins it onto its row. `None` where that
    /// rule is off or rejoins none.
    fn rejoined_within(&self, expr: &Expr, tail: TextRange) -> Option<(TextRange, String)> {
        if !self.rule.one_row.joins_literals() {
            return None;
        }
        let one_row = self.one_row();
        filter_map_within_expr(expr, Interpolations::Skip, |inner| {
            let range = inner.range();
            if !tail.contains(range.start()) || range.end() <= tail.end() {
                return None;
            }
            let column = self.column_at(range.start());
            one_row
                .rejoined(self.source, inner, inner.into(), column, 0)
                .map(|form| (range, form.into_owned()))
        })
        .into_iter()
        .min_by_key(|(range, _)| range.start())
    }

    /// True when joining `candidate` leaves its line inside the budget
    /// once `reflow-calls` has taken its turn on the row, and false for
    /// an interior no fold joins.
    pub(super) fn fits(&self, candidate: &Candidate, candidates: &[Candidate]) -> bool {
        let Some(width) = self.joined_width(candidate, candidates) else {
            return false;
        };
        self.shifted_column(candidate.pair.start()) + width <= self.code_line_length
    }

    /// True where `candidate`'s opened form `text`, its pair opening at
    /// `column`, leaves a statement row past the budget. That row runs
    /// through the first row of `text`, settled under the padding table,
    /// and is cut at the first argument list `reflow-calls` can explode or
    /// literal `reflow-collections` can expand on that row.
    pub(super) fn opens_past_the_budget(
        &self,
        candidate: &Candidate,
        text: &str,
        column: usize,
    ) -> bool {
        let range = candidate.expr.range();
        let row = TextRange::new(
            range.start(),
            self.source.text().line_end(range.start()).min(range.end()),
        );
        let padding = self.padding();
        let written = settled_width(
            self.source,
            padding,
            row,
            display_width(text.lines().next().unwrap_or_default()),
        );
        let calls = starting_within(self.source.explodable_arguments(), range, Ranged::start)
            .filter(|_| self.rule.one_row.closes());
        let literals = starting_within(self.source.expandable_literals(), range, Ranged::start)
            .filter(|_| self.rule.one_row.expands_literals());
        let head = calls
            .chain(literals)
            .map(|opener| TextRange::new(range.start(), opener.start() + TextSize::of('(')))
            .filter(|head| !self.source.contains_line_break(*head))
            .map(|head| settled_slice_width(self.source, padding, head))
            .fold(written, usize::min);
        column + head > self.code_line_length
    }

    /// True where `expr`, standing alone on a row one indent step past
    /// `indent`, lands across rows once the layout rules take their turn,
    /// which holds for
    ///
    /// - a collection literal written across rows, where
    ///   `reflow-collections` is off or no rejoined form of it fits that
    ///   row, and one written on one row that rule expands
    /// - a call or subscript holding an argument list `reflow-calls` can
    ///   explode, where that rule finds no one-row form fitting that row
    /// - any other call or subscript, and every one with `reflow-calls`
    ///   off, spanning rows or holding a literal `reflow-collections`
    ///   expands on that row
    pub(super) fn lands_across_rows(&self, expr: &Expr, indent: usize) -> bool {
        let column = item_indent(indent);
        let spans = self.source.contains_line_break(expr.range());
        let explodes_inside = starting_within(
            self.source.explodable_arguments(),
            expr.range(),
            Ranged::start,
        )
        .next()
        .is_some();
        match expr {
            Expr::Call(_) | Expr::Subscript(_) if self.rule.one_row.closes() && explodes_inside => {
                let one_row = self.one_row();
                let padding = self.padding();
                one_row
                    .condensed(self.source, expr, expr.into())
                    .is_none_or(|form| {
                        !one_row.fits(
                            column + one_row.text_width(self.source, padding, &form, expr.range()),
                        )
                    })
            }
            Expr::Call(_) | Expr::Subscript(_)
                if !self.rule.one_row.closes() || !explodes_inside =>
            {
                let range = expr.range();
                let padding = self.padding();
                let width = |range| settled_slice_width(self.source, padding, range);
                spans || {
                    let one_row = self.one_row();
                    any_over_expr_within(expr, Interpolations::Skip, |inner| {
                        one_row.expands(
                            self.source,
                            inner,
                            inner.into(),
                            column + width(TextRange::new(range.start(), inner.start())),
                            width(TextRange::new(inner.end(), range.end())),
                            padding,
                        )
                    })
                }
            }
            _ if is_layoutable(expr) => {
                if spans {
                    !self.rule.one_row.joins_literals()
                        || self
                            .one_row()
                            .rejoined(self.source, expr, expr.into(), column, 0)
                            .is_none()
                } else {
                    self.one_row().expands(
                        self.source,
                        expr,
                        expr.into(),
                        column,
                        0,
                        self.padding(),
                    )
                }
            }
            _ => false,
        }
    }

    /// True where joining `candidate` crosses the budget on its row from
    /// the column [`Self::fits`] reads, the measure a break answers. An
    /// interior no fold joins overflows outright.
    pub(super) fn overflows(&self, candidate: &Candidate, candidates: &[Candidate]) -> bool {
        if let Some(bare) = candidate.bare.as_deref()
            && !self.source.contains_line_break(candidate.pair)
            && !self.has_edits_before(candidate.pair.start())
            && !candidates
                .iter()
                .take_while(|outer| outer.pair.start() < candidate.pair.start())
                .any(|outer| outer.inner.contains_range(candidate.pair))
        {
            let row_start = self.source.text().line_start(candidate.pair.start());
            let tail = self.source.row_tail(candidate.pair.end());
            let full_row = self.source.slice(TextRange::new(row_start, tail.end()));
            if memchr(b'%', full_row.as_bytes()).is_none()
                && !full_row.contains("format")
                && (!self.rule.simplifies_comprehensions || !full_row.contains("dict"))
            {
                let prefix = self.source.logical_line_start(candidate.pair.start());
                let raw_col = display_width(
                    self.source
                        .slice(TextRange::new(row_start, candidate.pair.start())),
                );
                let col = if memchr(b'=', self.source.slice(prefix).as_bytes()).is_none() {
                    raw_col
                } else {
                    self.reservations.table().column_under(
                        self.source,
                        &self.edits,
                        candidate.pair.start(),
                        raw_col,
                    )
                };
                if col
                    + display_width(bare)
                    + candidate.flush.spaces()
                    + self.source.tail_width(tail)
                    <= self.code_line_length
                {
                    return false;
                }
            }
        }
        let Some(width) = self.joined_width(candidate, candidates) else {
            return true;
        };
        let row = self.shifted_column(candidate.pair.start())
            + width
            + self.tail_width(candidate.pair, candidates);
        row > self.code_line_length
    }

    /// Emits the [`fold_edits`] closing each line-spanning whitespace run
    /// inside `candidate`'s interior, then its
    /// [`narrowing_edits_within`].
    pub(super) fn push_fold_edits(&mut self, candidate: &Candidate) {
        let narrowed = narrowing_edits_within(self.source, candidate.expr, self.padding());
        for edit in fold_edits(self.source, candidate.inner)
            .into_iter()
            .chain(narrowed)
        {
            insert_edit(&mut self.edits, edit);
        }
    }

    /// The edits shedding `candidate` in place, leaving its breaks where
    /// the source wrote them: the opening paren with the horizontal
    /// whitespace around it up to a break on either side, and the span
    /// from the interior's end through the closing paren. `None` where
    /// the removals, read beside every in-place removal the pass already
    /// made, do not preserve the statement tree, the shape a pair
    /// outside any enclosing bracket takes once its boundary break loses
    /// the paren that licensed it.
    pub(super) fn shed_in_place_edits(&self, candidate: &Candidate) -> Option<[Edit; 2]> {
        let pair = candidate.pair;
        let text = self.source.text();
        let after = &text[pair.start().to_usize() + 1..];
        let trailing = after.text_len() - after.trim_whitespace_start().text_len();
        let mut open = TextRange::at(pair.start(), TextSize::of('(') + trailing);
        // The paren gone, whitespace ahead of it would trail its row, so
        // a break directly past the span pulls that run into the span.
        if text[open.end().to_usize()..].starts_with(['\r', '\n']) {
            let before = &text[..pair.start().to_usize()];
            let leading = before.text_len() - before.trim_whitespace_end().text_len();
            open = TextRange::new(open.start() - leading, open.end());
        }
        let removals = candidate.flush.flanking(open, candidate.closing());
        let mut landed = self.in_place.clone();
        for removal in &removals {
            insert_edit(&mut landed, removal.clone());
        }
        edits_preserve_tree(self.source, pair, &landed).then_some(removals)
    }
}

/// The edits closing each line-spanning whitespace run inside `inner`, to
/// a single space between two tokens and to nothing against a bracket,
/// ascending by start. A run holding a break that stacks a string run
/// one part per row stays as written.
pub(super) fn fold_edits(source: &Source, inner: TextRange) -> Vec<Edit> {
    let text = source.slice(inner);
    let stacked = string_run_breaks(source, inner);
    soft_wrap_runs(text)
        .filter_map(|(begin, len)| {
            let start = inner.start() + text[..begin].text_len();
            let span = TextRange::at(start, text[begin..begin + len].text_len());
            (!stacked.iter().any(|&at| span.contains(at))).then(|| {
                if run_closes_to_a_space(text, begin, len) {
                    Edit::range_replacement(" ".to_owned(), span)
                } else {
                    Edit::range_deletion(span)
                }
            })
        })
        .collect()
}
