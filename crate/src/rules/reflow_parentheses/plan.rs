//! Reads each grouping pair into the reflow it earns, the shed against
//! the parse the bare form produces and the break against the rows its
//! interior divides into, beside the calls a later explode reshapes. A
//! boolean chain or a conditional expression forming a test, a `return`
//! value, an assignment value, or the last element of a bare tuple
//! standing as one earns a pair the break adds around it.

use std::{borrow::Cow, cmp::Reverse};

use ruff_diagnostics::Edit;
use ruff_python_ast::{
    AnyNodeRef, Expr, Number, Operator, OperatorPrecedence, UnaryOp, token::TokenKind,
    visitor::source_order::TraversalSignal,
};
use ruff_text_size::{Ranged, TextRange, TextSize};

use super::{
    chain::{Sheds, divides},
    flush::Flush,
    measure::fold_edits,
};
use crate::{
    primitives::{
        edit::apply_inline_edits,
        fracture::outermost,
        inline::{carries_a_continuation, folded_line_form},
        range::overlaps,
        slots::starting_within,
        splice::splice_preserves_tree,
        tokens::{is_closer, is_opener, string_run_breaks, tokens_within},
        walk::{Interpolations, ParentedProbe, filter_map_over_exprs, walk_parented_exprs},
    },
    source::Source,
};

/// One grouping pair a reflow reaches, carrying the expression it
/// wraps, that expression's range and single-line form, whether the
/// pair links a wider chain as one of its operands, whether the pair
/// comes off without moving either the parse or the grouping a reader
/// sees, the sides on which the pair runs into an identifier character,
/// whether a break lands every operand on a row of its own, and whether
/// the expression is the whole value of a `return` or an assignment. A
/// pair the break adds spans the bare expression, so its `pair` and
/// `inner` match. `reach` is the furthest `inner` end among this
/// candidate and those ahead of it in its list.
pub(super) struct Candidate<'src> {
    pub(super) bare: Option<Cow<'src, str>>,
    pub(super) expr: &'src Expr,
    pub(super) flush: Flush,
    pub(super) inner: TextRange,
    pub(super) links: bool,
    pub(super) pair: TextRange,
    pub(super) reach: TextSize,
    pub(super) sheds: bool,
    pub(super) stacks: bool,
    pub(super) value: bool,
}

impl Candidate<'_> {
    /// The two edits taking out every layer the pair wraps inside its
    /// outermost one: the span from the next layer's `(` to the interior
    /// and from the interior through the next layer's `)`, or `None`
    /// where the pair wraps no further layer.
    pub(super) fn inner_layer_removals(&self, source: &Source) -> Option<[Edit; 2]> {
        if self.adds() {
            return None;
        }
        let paren = TextSize::of('(');
        let open = tokens_within(
            source,
            TextRange::new(self.pair.start() + paren, self.inner.start()),
        )
        .find(|token| token.kind() == TokenKind::Lpar)?;
        let close = tokens_within(
            source,
            TextRange::new(self.inner.end(), self.pair.end() - paren),
        )
        .filter(|token| token.kind() == TokenKind::Rpar)
        .last()?;
        Some([
            Edit::range_deletion(TextRange::new(open.start(), self.inner.start())),
            Edit::range_deletion(TextRange::new(self.inner.end(), close.end())),
        ])
    }

    /// The two edits removing just the outer characters of a pair
    /// inside an open fold, whose inner layers are handled separately.
    fn lone_paren_removals(&self) -> [Edit; 2] {
        let paren = TextSize::of('(');
        self.flush.flanking(
            TextRange::at(self.pair.start(), paren),
            TextRange::at(self.pair.end() - paren, paren),
        )
    }

    /// True for a pair the break adds around a bare expression rather
    /// than one the source wrote.
    pub(super) fn adds(&self) -> bool {
        self.pair == self.inner
    }

    /// The span from the end of the interior through the pair's `)`,
    /// every layer the pair wraps included.
    pub(super) fn closing(&self) -> TextRange {
        TextRange::new(self.inner.end(), self.pair.end())
    }

    /// The edits the pair takes inside an open fold: its
    /// [`Self::inner_layer_removals`], and its
    /// [`Self::lone_paren_removals`] where the rule sheds it.
    pub(super) fn collapsed_removals(&self, source: &Source) -> impl Iterator<Item = Edit> {
        let lone = self.sheds.then(|| self.lone_paren_removals());
        self.inner_layer_removals(source)
            .into_iter()
            .chain(lone)
            .flatten()
    }

    /// The span from the pair's `(` to the start of the interior, every
    /// layer the pair wraps included.
    pub(super) fn opening(&self) -> TextRange {
        TextRange::new(self.pair.start(), self.inner.start())
    }

    /// The two edits taking the pair's own parentheses out, each
    /// leaving a space where the side runs into an identifier
    /// character.
    pub(super) fn paren_removals(&self) -> [Edit; 2] {
        self.flush.flanking(self.opening(), self.closing())
    }
}

/// Collects a candidate per grouping pair, reading each expression
/// against the chain of nodes enclosing it, optionally restricting the
/// walk to expressions overlapping `windows`.
struct Probe<'src, 'w> {
    found: Vec<Candidate<'src>>,
    source: &'src Source,
    windows: Option<&'w [TextRange]>,
}

impl<'src> ParentedProbe<'src> for Probe<'src, '_> {
    fn probe(
        &mut self,
        expr: &'src Expr,
        parent: AnyNodeRef<'src>,
        ancestors: &[AnyNodeRef<'src>],
    ) -> TraversalSignal {
        if let Some(windows) = self.windows
            && !overlaps(expr.range(), windows)
        {
            return TraversalSignal::Skip;
        }
        if let Some(found) = candidate(self.source, expr, parent, ancestors) {
            self.found.push(found);
        }
        TraversalSignal::Traverse
    }
}

/// Collects only written pairs spanning line breaks so the second seat
/// can skip single-line pairs and empty modules without running full
/// candidate validation over the entire AST.
struct SpanningProbe<'src> {
    pairs: Vec<TextRange>,
    source: &'src Source,
}

impl<'src> ParentedProbe<'src> for SpanningProbe<'src> {
    fn probe(
        &mut self,
        expr: &'src Expr,
        parent: AnyNodeRef<'src>,
        ancestors: &[AnyNodeRef<'src>],
    ) -> TraversalSignal {
        if let Some(pair) = self.source.parenthesized_range(expr.into(), parent)
            && self.source.contains_line_break(pair)
            && written_candidate(self.source, expr, parent, ancestors, pair).is_some()
        {
            self.pairs.push(pair);
        }
        TraversalSignal::Traverse
    }
}

/// The depth of each line break inside `inner`, counting the brackets
/// `inner` itself opens that `shed` reports this pass leaves standing.
pub(super) fn break_depths<'a>(
    source: &'a Source,
    inner: TextRange,
    shed: Sheds<'a>,
) -> impl Iterator<Item = usize> + 'a {
    let mut depth = 0_usize;
    tokens_within(source, inner).filter_map(move |token| {
        if !shed(token.range()) {
            if is_opener(token.kind()) {
                depth += 1;
            } else if is_closer(token.kind()) {
                depth = depth.saturating_sub(1);
            }
        }
        (token.kind() == TokenKind::NonLogicalNewline).then_some(depth)
    })
}

/// True when every line break inside `inner` sits within a bracket
/// `inner` itself opens and `shed` reports this pass leaves standing.
pub(super) fn breaks_held_inside(source: &Source, inner: TextRange, shed: Sheds) -> bool {
    break_depths(source, inner, shed).all(|depth| depth > 0)
}

/// Every grouping pair the module carries a candidate for, ascending by
/// start with an enclosing pair ahead of the pairs it holds.
pub(super) fn candidates(source: &Source) -> Vec<Candidate<'_>> {
    candidates_in(source, None)
}

/// Every grouping pair overlapping one of `windows` (ascending disjoint
/// logical-line spans), ascending by start with an enclosing pair ahead
/// of the pairs it holds.
pub(super) fn candidates_within<'src>(
    source: &'src Source,
    windows: &[TextRange],
) -> Vec<Candidate<'src>> {
    candidates_in(source, Some(windows))
}

/// The logical-line ranges of every written candidate pair that spans a
/// line break, ordered identically to [`candidates`] without validating
/// single-line or added pairs.
pub(super) fn spanning_lines(source: &Source) -> Vec<TextRange> {
    let mut probe = SpanningProbe {
        pairs: Vec::new(),
        source,
    };
    walk_parented_exprs(source.ast(), &mut probe);
    probe
        .pairs
        .sort_unstable_by_key(|pair| (pair.start(), Reverse(pair.end())));
    probe
        .pairs
        .into_iter()
        .map(|pair| {
            TextRange::new(
                source.logical_line_start(pair.start()).start(),
                source.logical_line_tail(pair.end()).end(),
            )
        })
        .collect()
}

fn candidates_in<'src>(
    source: &'src Source,
    windows: Option<&[TextRange]>,
) -> Vec<Candidate<'src>> {
    let mut probe = Probe {
        found: Vec::new(),
        source,
        windows,
    };
    walk_parented_exprs(source.ast(), &mut probe);
    let mut found = probe.found;
    found.sort_unstable_by_key(|c| (c.pair.start(), Reverse(c.pair.end())));
    let written: Vec<TextSize> = found
        .iter()
        .filter(|c| !c.adds())
        .map(|c| c.pair.start())
        .collect();
    found.retain(|c| !c.adds() || folds_inside_pairs(source, c.inner, &written));
    let mut reach = TextSize::default();
    for candidate in &mut found {
        reach = reach.max(candidate.inner.end());
        candidate.reach = reach;
    }
    found
}

/// The first of `candidates` whose interior holds `range`, found past
/// the leading run whose interiors all end short of it.
pub(super) fn enclosing<'c, 'src>(
    candidates: &'c [Candidate<'src>],
    range: TextRange,
) -> Option<&'c Candidate<'src>> {
    let from = candidates.partition_point(|other| other.reach < range.end());
    candidates[from..]
        .iter()
        .take_while(|other| other.pair.start() <= range.start())
        .find(|other| other.inner.contains_range(range))
}

/// True where every line break inside `inner` closes by folding a pair the
/// source wrote, each break sitting directly inside a pair whose `(` opens
/// at one of `written`, and no comment, no string spanning rows, no string
/// run stacked one part per row, and no method-chain link opening a row
/// sits inside `inner`.
fn folds_inside_pairs(source: &Source, inner: TextRange, written: &[TextSize]) -> bool {
    let stacked = string_run_breaks(source, inner);
    let mut open = Vec::new();
    let mut after_break = false;
    tokens_within(source, inner).all(|token| {
        let kind = token.kind();
        if is_opener(kind) {
            open.push(token.start());
        } else if is_closer(kind) {
            open.pop();
        }
        let holds = match kind {
            TokenKind::NonLogicalNewline => {
                stacked.binary_search(&token.start()).is_err()
                    && open
                        .last()
                        .is_some_and(|start| written.binary_search(start).is_ok())
            }
            TokenKind::Comment => false,
            TokenKind::Dot => !after_break,
            _ => !source.contains_line_break(token.range()),
        };
        after_break = kind == TokenKind::NonLogicalNewline;
        holds
    })
}

/// The range of every call no other call encloses, ascending by start,
/// the calls `reflow-calls` explodes first on an overflowing row.
pub(super) fn outermost_calls(source: &Source) -> Vec<TextRange> {
    outermost(filter_map_over_exprs(
        &source.ast().body,
        Interpolations::Skip,
        |expr| expr.as_call_expr().map(Ranged::range),
    ))
}

/// The columns the pairs shed inside `range` give back, two per pair
/// less the spaces its flush sides keep.
pub(super) fn shed_columns(range: TextRange, candidates: &[Candidate]) -> usize {
    shedding_inside(range, candidates)
        .map(|other| 2 - other.flush.spaces())
        .sum()
}

/// The candidates this pass sheds whose pair sits inside `range`.
pub(super) fn shedding_inside<'c, 'src>(
    range: TextRange,
    candidates: &'c [Candidate<'src>],
) -> impl Iterator<Item = &'c Candidate<'src>> {
    starting_within(candidates, range, |other| other.pair.start())
        .filter(move |other| other.sheds && range.contains_range(other.pair))
}

/// True where removing a parenthesis pair around `expr` inside `parent`
/// is guaranteed to break syntax, alter operator precedence or
/// associativity, or collapse boolean grouping.
fn cannot_shed(source: &Source, expr: &Expr, parent: AnyNodeRef) -> bool {
    let inner_prec = OperatorPrecedence::from(expr);
    match parent {
        AnyNodeRef::ExprAttribute(attr) if expr.range() == attr.value.range() => {
            inner_prec < OperatorPrecedence::CallAttribute
                || matches!(
                    expr,
                    Expr::NumberLiteral(number)
                        if matches!(number.value, Number::Int(_))
                            && !matches!(
                                source.slice(expr.range()).as_bytes().get(..2),
                                Some(b"0x" | b"0X" | b"0b" | b"0B" | b"0o" | b"0O")
                            )
                )
        }
        AnyNodeRef::ExprAwait(_) => inner_prec < OperatorPrecedence::Await,
        AnyNodeRef::ExprBinOp(outer) => {
            let outer_prec = OperatorPrecedence::from(outer.op);
            if outer.op == Operator::Pow {
                if expr.range() == outer.left.range() {
                    inner_prec <= outer_prec
                } else {
                    inner_prec < OperatorPrecedence::PosNegBitNot
                }
            } else {
                inner_prec < outer_prec
                    || (inner_prec == outer_prec && expr.range() == outer.right.range())
            }
        }
        AnyNodeRef::ExprBoolOp(outer) => {
            matches!(expr, Expr::BoolOp(_)) || inner_prec < OperatorPrecedence::from(outer.op)
        }
        AnyNodeRef::ExprCall(call) if expr.range() == call.func.range() => {
            inner_prec < OperatorPrecedence::CallAttribute
        }
        AnyNodeRef::ExprCompare(_) => {
            inner_prec <= OperatorPrecedence::ComparisonsMembershipIdentity
        }
        AnyNodeRef::ExprIf(outer) => {
            if expr.range() == outer.orelse.range() {
                inner_prec < OperatorPrecedence::Lambda
            } else {
                inner_prec <= OperatorPrecedence::IfElse
            }
        }
        AnyNodeRef::ExprSubscript(sub) if expr.range() == sub.value.range() => {
            inner_prec < OperatorPrecedence::CallAttribute
        }
        AnyNodeRef::ExprUnaryOp(outer) => match outer.op {
            UnaryOp::Not => inner_prec < OperatorPrecedence::Not,
            UnaryOp::Invert | UnaryOp::UAdd | UnaryOp::USub => {
                inner_prec < OperatorPrecedence::PosNegBitNot
            }
        },
        _ => false,
    }
}

/// The candidate `expr` contributes, or `None` where the pair carries
/// syntax or neither direction is open to it. An interior no fold joins
/// still qualifies where the brackets inside it hold its breaks and
/// where a break can divide it into rows, with `sheds` carrying whether
/// removal holds both the parse and the grouping a reader sees. An
/// expression no pair encloses contributes the pair [`added`] reads.
fn candidate<'src>(
    source: &'src Source,
    expr: &'src Expr,
    parent: AnyNodeRef,
    ancestors: &[AnyNodeRef],
) -> Option<Candidate<'src>> {
    let Some(pair) = source.parenthesized_range(expr.into(), parent) else {
        return added(source, expr, parent, ancestors);
    };
    written_candidate(source, expr, parent, ancestors, pair)
}

/// The candidate a written parenthesis `pair` around `expr` contributes.
fn written_candidate<'src>(
    source: &'src Source,
    expr: &'src Expr,
    parent: AnyNodeRef,
    ancestors: &[AnyNodeRef],
    pair: TextRange,
) -> Option<Candidate<'src>> {
    // A walrus binding keeps its pair whatever the context, a pair
    // holding a comment stays, a multi-line return annotation belongs
    // to `reflow-signatures`, and a backslash continuing a row inside
    // the pair belongs to `shed-backslash-continuations`, so none of
    // them yields a candidate.
    if expr.is_named_expr()
        || (is_return_annotation(expr, parent) && source.contains_line_break(pair))
        || !source.comment_ranges().comments_in_range(pair).is_empty()
        || carries_a_continuation(source.slice(pair))
    {
        return None;
    }
    let inner = expr.range();
    let bare = folded_line_form(source, expr, source.slice(inner));
    // A conditional expression its author spread across rows has no fold
    // to rejoin it, so only a one-row conditional divides.
    let chains = divides(expr.into()) && (bare.is_some() || !expr.is_if_expr());
    if bare.is_none() && !chains && !breaks_held_inside(source, inner, &|_| false) {
        return None;
    }
    let flush = Flush::of(source, pair);
    let sheds = !cannot_shed(source, expr, parent) && {
        let probe = flush.padded(bare.as_deref().unwrap_or_else(|| source.slice(inner)));
        splice_preserves_tree(source, pair, &probe)
    };
    (sheds || chains).then_some(Candidate {
        bare,
        expr,
        flush,
        inner,
        links: ancestors
            .iter()
            .filter_map(|node| node.as_expr_ref())
            .any(divides),
        pair,
        reach: TextSize::default(),
        sheds,
        stacks: stacks(expr, parent),
        value: stands_as_value(inner, parent),
    })
}

/// The candidate for a pair the break adds around `expr`, a boolean
/// chain or a conditional expression that forms the test of an `if`,
/// `elif`, or `while`, the value of a `return` or an assignment, or the
/// last element of a bare tuple standing as such a value, read at the
/// one row folding its soft breaks leaves. `None` for any other
/// expression, since a pair anywhere else would sit inside a bracket or
/// open mid-row. [`candidates`] keeps one spanning rows only where
/// [`folds_inside_pairs`] holds.
fn added<'src>(
    source: &'src Source,
    expr: &'src Expr,
    parent: AnyNodeRef,
    ancestors: &[AnyNodeRef],
) -> Option<Candidate<'src>> {
    let inner = expr.range();
    let slot = match parent {
        AnyNodeRef::ExprTuple(tuple) => {
            !tuple.parenthesized
                && tuple.elts.last().is_some_and(|last| last.range() == inner)
                && matches!(ancestors, [.., held, _] if stands_as_value(tuple.range(), *held))
        }
        _ => is_test(inner, parent) || stands_as_value(inner, parent),
    };
    if !slot || !matches!(expr, Expr::BoolOp(_) | Expr::If(_)) {
        return None;
    }
    let bare = if source.contains_line_break(inner) {
        apply_inline_edits(source, inner, &fold_edits(source, inner))
    } else {
        Cow::Borrowed(source.slice(inner))
    };
    Some(Candidate {
        bare: Some(bare),
        expr,
        flush: Flush::of(source, inner),
        inner,
        links: false,
        pair: inner,
        reach: TextSize::default(),
        sheds: false,
        stacks: stacks(expr, parent),
        value: stands_as_value(inner, parent),
    })
}

/// True where `range` is the test of the `if`, `elif`, or `while`
/// statement `parent`.
fn is_test(range: TextRange, parent: AnyNodeRef) -> bool {
    match parent {
        AnyNodeRef::StmtIf(stmt) => {
            stmt.test.range() == range
                || stmt.elif_else_clauses.iter().any(|clause| {
                    clause
                        .test
                        .as_ref()
                        .is_some_and(|test| test.range() == range)
                })
        }
        AnyNodeRef::StmtWhile(stmt) => stmt.test.range() == range,
        _ => false,
    }
}

/// True where `expr` is a boolean chain forming the test of `parent`,
/// the shape a break lands one operand per row whatever its width.
fn stacks(expr: &Expr, parent: AnyNodeRef) -> bool {
    expr.is_bool_op_expr() && is_test(expr.range(), parent)
}

/// True where `range` is the value the `return` or assignment `node`
/// holds.
fn stands_as_value(range: TextRange, node: AnyNodeRef) -> bool {
    let value = match node {
        AnyNodeRef::StmtAnnAssign(stmt) => stmt.value.as_deref(),
        AnyNodeRef::StmtAssign(stmt) => Some(&*stmt.value),
        AnyNodeRef::StmtAugAssign(stmt) => Some(&*stmt.value),
        AnyNodeRef::StmtReturn(stmt) => stmt.value.as_deref(),
        _ => None,
    };
    value.is_some_and(|value| value.range() == range)
}

/// True when `expr` is the return annotation of the function `parent`.
fn is_return_annotation(expr: &Expr, parent: AnyNodeRef) -> bool {
    matches!(
        parent,
        AnyNodeRef::StmtFunctionDef(fd)
            if fd.returns.as_deref().is_some_and(|ann| ann.range() == expr.range())
    )
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;
    use crate::testing::parse;

    /// The text of each expression in `src` the break adds a pair around.
    fn added_around(src: &str) -> Vec<String> {
        let source = parse(src);
        candidates(&source)
            .iter()
            .filter(|candidate| candidate.adds())
            .map(|candidate| source.slice(candidate.inner).to_owned())
            .collect()
    }

    #[test]
    fn enclosing_finds_the_candidate_a_walk_of_the_whole_list_finds() {
        let source = parse(
            "a = ((b) + (c or (d)))\ne = (f)\ng = [(h), ((i) + (j))]\nif (k) and ((l)):\n    pass\n",
        );
        let found = candidates(&source);
        assert!(found.len() > 8);
        for candidate in &found {
            let walked = found
                .iter()
                .find(|outer| outer.inner.contains_range(candidate.pair));
            assert_eq!(
                enclosing(&found, candidate.pair).map(|outer| outer.pair),
                walked.map(|outer| outer.pair),
            );
        }
    }

    #[rstest]
    #[case("if a and b:\n    pass\n", "a and b")]
    #[case("if x:\n    pass\nelif a or b:\n    pass\n", "a or b")]
    #[case("while a and b:\n    pass\n", "a and b")]
    #[case("def f():\n    return a if b else c\n", "a if b else c")]
    #[case("x = a and b\n", "a and b")]
    #[case("x: int = a if b else c\n", "a if b else c")]
    #[case("x += a or b\n", "a or b")]
    #[case("x = y, a if b else c\n", "a if b else c")]
    #[case("x = a if (b\n    and c) else d\n", "a if (b\n    and c) else d")]
    fn added_pairs_open_on_a_statement_slot(#[case] src: &str, #[case] expected: &str) {
        assert_eq!(added_around(src), [expected]);
    }

    #[rstest]
    #[case("assert a and b\n")]
    #[case("x = a if b else c, y\n")]
    #[case("x = (y, a if b else c)\n")]
    #[case("x = f(a and b)\n")]
    #[case("x = a + b\n")]
    #[case("x = (a and b)\n")]
    #[case("x = a and f(\n    b\n)\n")]
    #[case("x = a if [b,\n    c] else d\n")]
    #[case("x = a if (b.c\n    .d) else e\n")]
    #[case("x = a if (b  # note\n    and c) else d\n")]
    fn added_pairs_skip_every_other_expression(#[case] src: &str) {
        assert!(added_around(src).is_empty());
    }

    #[rstest]
    #[case("if a and b:\n    pass\n", true)]
    #[case("while (a or b):\n    pass\n", true)]
    #[case("if a if b else c:\n    pass\n", false)]
    #[case("x = a and b\n", false)]
    fn a_boolean_test_stacks_its_operands(#[case] src: &str, #[case] expected: bool) {
        let source = parse(src);
        assert_eq!(candidates(&source)[0].stacks, expected);
    }

    #[rstest]
    #[case("x = (1).bit_length()\n", false)]
    #[case("x = (0x1).bit_length()\n", true)]
    #[case("x = (0b1).bit_length()\n", true)]
    #[case("x = (0o1).bit_length()\n", true)]
    #[case("x = (a + b).foo\n", false)]
    #[case("x = (a + b)[0]\n", false)]
    #[case("x = (a + b)()\n", false)]
    #[case("async def f():\n    return await (a + b)\n", false)]
    #[case("x = (a + b) * c\n", false)]
    #[case("x = a - (b - c)\n", false)]
    #[case("x = (a ** b) ** c\n", false)]
    #[case("x = a ** (b + c)\n", false)]
    #[case("x = a ** (-b)\n", true)]
    #[case("x = (a and b) and c\n", false)]
    #[case("x = (a and b) or c\n", false)]
    #[case("x = (a if b else c) and d\n", false)]
    #[case("x = (a == b) == c\n", false)]
    #[case("x = (a if b else c) if d else e\n", false)]
    #[case("x = a if b else (c if d else e)\n", true)]
    #[case("x = not (a and b)\n", false)]
    #[case("x = -(a + b)\n", false)]
    #[case("x = -(a ** b)\n", true)]
    fn syntactic_precedence_filter_agrees_with_candidate_sheds(
        #[case] src: &str,
        #[case] expected_sheds: bool,
    ) {
        let source = parse(src);
        let found = candidates(&source);
        let sheds = found.iter().any(|c| !c.adds() && c.sheds);
        assert_eq!(sheds, expected_sheds);
    }

    #[test]
    fn spanning_lines_and_candidates_within_match_full_walk() {
        let src = "x = (1)\ny = (\n    a\n    + b\n)\nz = (2)\n";
        let source = parse(src);
        let lines = spanning_lines(&source);
        assert_eq!(lines.len(), 1);
        let scoped = candidates_within(&source, &lines);
        assert_eq!(scoped.len(), 1);
        assert!(source.contains_line_break(scoped[0].pair));
    }
}
