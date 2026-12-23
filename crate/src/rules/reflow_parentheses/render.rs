//! Whether a pair breaks and the text it lands as, its brackets alone
//! on their rows and every operand led by the operator joining it to
//! the row above, or its interior whole on one row where that fits,
//! and the text a pair around one bracketed construct lands as once
//! that construct opens on the statement's row. Each operand renders
//! through the pairs this same pass sheds inside it, and joins its own
//! rows where it fits one.

use ruff_diagnostics::Edit;
use ruff_source_file::UniversalNewlines;
use ruff_text_size::{Ranged, TextLen, TextRange, TextSize};

use super::{
    Shedder,
    chain::{Operand, divides, operands},
    measure::fold_edits,
    plan::{Candidate, break_depths, breaks_held_inside, shedding_inside},
};
use crate::{
    primitives::{
        comparison::narrowing_edits_within,
        edit::{apply_inline_edits, forward_start, insert_edit, replacement_or_deletion},
        fracture::outermost,
        inline::{display_width, folded_line_form, indent_width, settled_width, spans_rows},
        layout::{Separator, explode_parens, item_indent},
        range::blocks_span,
        slots::starting_within,
        splice::splice_preserves_tree,
        tokens::{CLOSERS, open_brackets, tokens_within},
        travel::{
            frozen_rows, hanging_block_through, hung_block_through, is_movable,
            opens_on_its_first_row,
        },
    },
    source::Source,
};

impl Shedder<'_, '_, '_> {
    /// True where a bracket this pass leaves standing still holds `pair`
    /// open, a bracket being a pair the source wrote rather than one the
    /// break adds.
    fn held_inside_a_bracket(&self, pair: TextRange, candidates: &[Candidate]) -> bool {
        let head = self.source.logical_line_start(pair.start());
        open_brackets(tokens_within(self.source, head))
            .iter()
            .any(|&start| {
                !starting_within(
                    candidates,
                    TextRange::at(start, TextSize::of('(')),
                    |other| other.pair.start(),
                )
                .any(|other| !other.adds() && other.sheds)
            })
    }

    /// True where every line break inside `inner` sits within a bracket
    /// `inner` opens and this pass leaves standing, and false for an
    /// interior carrying no break.
    fn holds_its_breaks_inside(&self, inner: TextRange, nested: &[Edit]) -> bool {
        self.source.contains_line_break(inner)
            && breaks_held_inside(self.source, inner, &covered_by(nested))
    }

    /// The text replacing `candidate`'s pair with the construct it holds,
    /// that construct's opening bracket landing on the pair's row and its
    /// rows hung from the statement's `indent`, rendered through the pairs
    /// inside it this pass sheds and each fractured argument list inside
    /// it `reflow-calls` joins, per [`Self::opened_nested`]. `None` unless
    /// the pair holds the whole value of a `return` or an assignment and
    /// that value is a construct [`Self::lands_across_rows`] reports, and
    /// `None` where the rows cannot hang from that indent or the opened
    /// row runs past the budget.
    fn opened_form(
        &self,
        candidate: &Candidate,
        candidates: &[Candidate],
        indent: usize,
    ) -> Option<String> {
        if !candidate.value {
            return None;
        }
        let column = self.shifted_column(candidate.pair.start());
        if !self.opens_inside_the_budget(candidate, candidates, indent, column) {
            return None;
        }
        let nested = self.opened_nested(candidate, candidates);
        let block = hanging_block_through(self.source, candidate.inner, &nested, indent)?;
        let text = candidate.flush.padded(&block).into_owned();
        splice_preserves_tree(self.source, candidate.pair, &text).then_some(text)
    }

    /// True where `candidate`'s value lands across rows from a statement
    /// at `indent`, per [`Self::lands_across_rows`], and its opened row,
    /// the pair opening at `column`, stays inside the budget, per
    /// [`Self::opens_past_the_budget`]. Both read the text that value
    /// lands as, meaning this module reparsed once with every edit
    /// `simplify-comprehensions` plans applied, where one of them falls
    /// inside the value, measured as the same candidate there.
    fn opens_inside_the_budget(
        &self,
        candidate: &Candidate,
        candidates: &[Candidate],
        indent: usize,
        column: usize,
    ) -> bool {
        let range = candidate.expr.range();
        if let Some(landed) = self.landed
            && self
                .simplified()
                .iter()
                .any(|group| range.contains_range(blocks_span(group)))
        {
            let pair = forward_start(candidate.pair.start(), landed.map);
            return pair
                .and_then(|start| {
                    let opening = TextRange::at(start, TextSize::of('('));
                    starting_within(landed.candidates, opening, |other| other.pair.start()).next()
                })
                .is_some_and(|other| {
                    landed
                        .shedder
                        .opens_inside_the_budget(other, landed.candidates, indent, column)
                });
        }
        let nested = self.opened_nested(candidate, candidates);
        let block = hung_block_through(self.source, candidate.inner, &nested, indent);
        self.lands_across_rows(candidate.expr, indent)
            && !self.opens_past_the_budget(candidate, &candidate.flush.padded(&block), column)
    }

    /// The [`nested_shed_edits`] an opened `candidate` renders through,
    /// together with its [`Self::argument_folds`], so the opened rows hang
    /// as `reflow-calls` leaves them.
    fn opened_nested(&self, candidate: &Candidate, candidates: &[Candidate]) -> Vec<Edit> {
        let mut edits = nested_shed_edits(candidate, candidates);
        edits.extend(self.argument_folds(candidate));
        outermost(edits)
    }

    /// The [`fold_edits`] closing each fractured argument list inside
    /// `candidate` that `reflow-calls` joins, ascending by start.
    fn argument_folds(&self, candidate: &Candidate) -> Vec<Edit> {
        self.one_row()
            .joins(self.source, candidate.expr)
            .ranges()
            .flat_map(|range| fold_edits(self.source, range))
            .collect()
    }

    /// True where a break can possibly own `candidate`'s shape, checked
    /// before computing line widths or forcing forecast tables.
    pub(super) fn may_break(&self, candidate: &Candidate, candidates: &[Candidate]) -> bool {
        !candidate.links
            && divides(candidate.expr.into())
            && !self.held_inside_a_bracket(candidate.pair, candidates)
    }

    /// The edits closing the soft breaks inside each operand of `chain`
    /// that joins onto one row, read through `nested`, together with each
    /// of `narrowing` inside an operand that spans rows. An operand joins
    /// where no break inside it sits within a bracket it opens and this
    /// pass leaves standing, and where its joined form, narrowed and
    /// settled under the padding table, fits behind its operator one
    /// indent step past `indent`.
    fn operand_folds(
        &self,
        chain: &[Operand],
        nested: &[Edit],
        narrowing: &[Edit],
        indent: usize,
    ) -> Vec<Edit> {
        let item = item_indent(indent);
        let shed = covered_by(nested);
        chain
            .iter()
            .filter(|operand| {
                break_depths(self.source, operand.range, &shed).all(|depth| depth == 0)
            })
            .flat_map(|operand| {
                let mut folds = fold_edits(self.source, operand.range);
                if self.source.contains_line_break(operand.range) {
                    folds.extend(starting_within(narrowing, operand.range, Ranged::start).cloned());
                }
                let row = apply_inline_edits(
                    self.source,
                    operand.range,
                    &outermost([nested, &folds].concat()),
                );
                let lead = operand.lead_width();
                let width = settled_width(
                    self.source,
                    self.padding(),
                    operand.range,
                    display_width(&row),
                );
                let fits = item + lead + width <= self.code_line_length;
                (fits && !spans_rows(&row)).then_some(folds)
            })
            .flatten()
            .collect()
    }

    /// The indent of the row `pair`'s own statement opens on, the seat a
    /// break hangs its rows from, read past the trivia ahead of that
    /// statement.
    fn statement_indent(&self, pair: TextRange) -> usize {
        let head = self.source.logical_line_start(pair.start());
        let opens_at = self
            .source
            .first_token_offset_in_range(head, |token| !token.kind().is_trivia())
            .unwrap_or(pair.start());
        self.source.line_indent_width(opens_at)
    }

    /// The text breaking `candidate`'s pair across rows, `None` where a
    /// break does not own the pair's shape. The interior holds one row of
    /// its own where its joined form, narrowed through its
    /// [`narrowing_edits_within`] and settled under the padding table,
    /// fits a row one indent step in, unless `candidate` stacks, and takes
    /// one row per operand otherwise, each operand joining its own rows
    /// where [`Self::operand_folds`] holds. Every row renders through the
    /// pairs `candidate` encloses that this pass sheds.
    pub(super) fn broken_form(
        &self,
        candidate: &Candidate,
        candidates: &[Candidate],
    ) -> Option<String> {
        let Candidate { inner, pair, .. } = *candidate;
        if candidate.links || self.held_inside_a_bracket(pair, candidates) {
            return None;
        }
        let nested = nested_shed_edits(candidate, candidates);
        if self.holds_its_breaks_inside(inner, &nested) {
            return None;
        }
        // A pair the break adds folds the soft breaks inside it, each of
        // which sits in a pair the source wrote.
        let nested = if candidate.adds() {
            outermost([nested, fold_edits(self.source, inner)].concat())
        } else {
            nested
        };
        let sheds_pair = |range: TextRange| nested.iter().any(|edit| edit.start() == range.start());
        let chain = operands(self.source, candidate.expr, &sheds_pair)?;
        let indent = self.statement_indent(pair);
        let item = item_indent(indent);
        let padding = self.padding();
        let narrowing = narrowing_edits_within(self.source, candidate.expr, padding);
        let joined = apply_inline_edits(
            self.source,
            inner,
            &outermost([&nested[..], &narrowing].concat()),
        );
        let text = match folded_line_form(self.source, candidate.expr, &joined).filter(|row| {
            !candidate.stacks
                && item + settled_width(self.source, padding, inner, display_width(row))
                    <= self.code_line_length
        }) {
            Some(row) => wrapped(self.source, &row, indent),
            None => {
                let folds = self.operand_folds(&chain, &nested, &narrowing, indent);
                broken(
                    self.source,
                    &chain,
                    &outermost([nested, folds].concat()),
                    indent,
                )
            }
        };
        splice_preserves_tree(self.source, pair, &text).then_some(text)
    }

    /// Emits the replacement [`Self::broken_form`] writes for
    /// `candidate`'s pair, reporting whether the break owns the pair's
    /// shape.
    pub(super) fn push_break_edits(
        &mut self,
        candidate: &Candidate,
        candidates: &[Candidate],
    ) -> bool {
        let Some(text) = self.broken_form(candidate, candidates) else {
            return false;
        };
        // The replacement spans the whole pair and covers every nested
        // shed, which `outermost` then drops. A pair the source already
        // wrote in this shape earns no edit and still reports `true`.
        if text != self.source.slice(candidate.pair) {
            insert_edit(
                &mut self.edits,
                Edit::range_replacement(text, candidate.pair),
            );
        }
        true
    }

    /// Emits the text [`Self::opened_form`] writes for `candidate`'s
    /// pair, where it writes one, as the [`opened_edits`] landing it, or
    /// as one replacement of the pair where those edits do not land that
    /// text, and records the pair in `opened`.
    pub(super) fn push_opened_edits(&mut self, candidate: &Candidate, candidates: &[Candidate]) {
        let indent = self.statement_indent(candidate.pair);
        let Some(text) = self.opened_form(candidate, candidates, indent) else {
            return;
        };
        let nested = self.opened_nested(candidate, candidates);
        let edits = opened_edits(self.source, candidate, &nested, indent)
            .filter(|edits| apply_inline_edits(self.source, candidate.pair, edits) == text)
            .unwrap_or_else(|| vec![Edit::range_replacement(text, candidate.pair)]);
        self.opened.push(candidate.pair);
        for edit in edits {
            insert_edit(&mut self.edits, edit);
        }
    }
}

/// The edits opening `candidate` from a statement at `indent`: its own
/// paren removals, `nested`, the edits [`Shedder::opened_nested`] renders
/// its interior through, and the indent each continuation row those
/// edits leave takes once hung from `indent`, ascending and disjoint.
/// `None` where the interior cannot hang from that indent.
fn opened_edits(
    source: &Source,
    candidate: &Candidate,
    nested: &[Edit],
    indent: usize,
) -> Option<Vec<Edit>> {
    let inner = candidate.inner;
    let hung = hanging_block_through(source, inner, nested, indent)?;
    let mut edits = nested.to_vec();
    edits.extend(candidate.paren_removals());
    let rows = source
        .slice(inner)
        .universal_newlines()
        .filter(|row| {
            let at = inner.start() + row.start();
            !nested
                .iter()
                .any(|edit| edit.start() < at && at <= edit.end())
        })
        .zip(hung.universal_newlines())
        .skip(1);
    for (row, landed) in rows {
        let hang = &landed[..landed.len() - landed.trim_start().len()];
        let lead = TextRange::at(
            inner.start() + row.start(),
            row.as_str().text_len() - row.trim_start().text_len(),
        );
        if source.slice(lead) == hang {
            continue;
        }
        edits.push(replacement_or_deletion(lead, hang.to_owned()));
    }
    Some(outermost(edits))
}

/// The paren removals every candidate `candidate` encloses earns,
/// ascending by start, the text a break renders its operands through.
/// A candidate whose own removal shifts the parse keeps its pair and
/// contributes nothing.
fn nested_shed_edits(candidate: &Candidate, candidates: &[Candidate]) -> Vec<Edit> {
    outermost(
        shedding_inside(candidate.inner, candidates)
            .flat_map(Candidate::paren_removals)
            .collect(),
    )
}

/// The pair holding `chain` rewritten across rows, its `(` closing the
/// opening row, each operand on a row of its own one indent step past
/// `indent` behind the operator joining it to the row above, and its
/// `)` opening the row back at `indent`. Each operand renders through
/// `nested`.
fn broken(source: &Source, chain: &[Operand], nested: &[Edit], indent: usize) -> String {
    let item = item_indent(indent);
    explode_parens(
        source.newline_str(),
        indent,
        chain.len(),
        |out, row| {
            let Operand { lead, range } = chain[row];
            if let Some(operator) = lead {
                out.push_str(operator);
                out.push(' ');
            }
            let column = item + chain[row].lead_width();
            if stays_seated(source, range, column) {
                out.push_str(&apply_inline_edits(source, range, nested));
            } else {
                out.push_str(&hung_block_through(source, range, nested, item));
            }
        },
        Separator::None,
    )
}

/// True where the operand at `range` lands on the column its first row
/// already starts at, that row ends on no opening bracket, and a closing
/// bracket opens a continuation row at or left of that row's indent, the
/// shape a receiver broken inside its own brackets leaves. Such rows keep
/// their columns, since moving them one step in leaves a column a later
/// rule moves back.
fn stays_seated(source: &Source, range: TextRange, column: usize) -> bool {
    let block = source.slice(range);
    if source.column_of(range.start()) != column || opens_on_its_first_row(block) {
        return false;
    }
    let indent = source.line_indent_width(range.start());
    let frozen = frozen_rows(source, range);
    block
        .universal_newlines()
        .enumerate()
        .filter(|(row, line)| is_movable(*row, line, &frozen))
        .any(|(_, line)| indent_width(&line) <= indent && line.trim_start().starts_with(CLOSERS))
}

/// Builds the test of whether a range sits inside one of `edits`, which
/// a depth walk reads to pass over the parentheses this pass sheds.
fn covered_by(edits: &[Edit]) -> impl Fn(TextRange) -> bool + '_ {
    |range| edits.iter().any(|edit| edit.range().contains_range(range))
}

/// The pair holding `row` whole on one row of its own, one indent step
/// past `indent`, with its brackets opening and closing the rows around
/// it.
fn wrapped(source: &Source, row: &str, indent: usize) -> String {
    explode_parens(
        source.newline_str(),
        indent,
        1,
        |out, _| out.push_str(row),
        Separator::None,
    )
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;
    use crate::{
        rules::reflow_parentheses::chain::operands,
        testing::{first_expr, parse},
    };

    #[rstest]
    #[case("a and b", "(\n    a\n    and b\n)")]
    #[case("a and b and c", "(\n    a\n    and b\n    and c\n)")]
    #[case("a is not b", "(\n    a\n    is not b\n)")]
    #[case("a not  in b", "(\n    a\n    not in b\n)")]
    #[case("a + b * c", "(\n    a\n    + b * c\n)")]
    #[case("a if b else c", "(\n    a\n    if b\n    else c\n)")]
    fn broken_leads_each_row_with_its_operator(#[case] src: &str, #[case] expected: &str) {
        let source = parse(src);
        let expr = first_expr(&source);
        let holds = |_: TextRange| false;
        let chain = operands(&source, expr, &holds).expect("the source holds a chain");
        assert_eq!(broken(&source, &chain, &[], 0), expected);
    }
}
