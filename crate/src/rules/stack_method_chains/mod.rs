//! Breaks a fluent method chain across lines under two triggers, the
//! count trigger on a chain carrying more than `max_links` links and
//! the length trigger on one whose joined single-line form crosses
//! `code_line_length` from the column it lands at, which for a chain
//! inside an argument list `reflow_calls` explodes is the seat that rule
//! records, with the text trailing the chain on that row counted in. The
//! broken chain sits inside a parenthesis pair, its head holding the
//! receiver and the first link and every later link hanging beneath the
//! head's own dot, a receiver wider than `max_shift` taking the full
//! split. Both measures read the settled form, so a hand-wrapped link
//! counts at the width `reflow_calls` closes it to, and a chain inside a
//! broken chain's receiver or argument breaks in the same text where it
//! trips from the column the break lands it at. Neither trigger reaches
//! a replacement field, a `%` or `str.format()` interpolation
//! `prefer-fstring` converts where it lands outside a literal
//! `reflow-collections` expands and a signature `reflow-signatures` lays
//! out one parameter per line, a comment span, or a segment holding its
//! break.
//! `spine` divides a chain and `render` builds the replacement.

use std::{borrow::Cow, cell::OnceCell};

use memchr::memchr;
use ruff_diagnostics::Edit;
use ruff_python_ast::{AnyNodeRef, Expr, visitor::source_order::TraversalSignal};
use ruff_source_file::LineRanges;
use ruff_text_size::{Ranged, TextRange};

use crate::{
    config::{Config, MaxShift},
    primitives::{
        call_keywords::{CallTargets, module_call_params},
        edit::{insert_edit, narrowed_replacement, singleton_groups},
        fracture,
        inline::{display_width, end_column},
        layout::item_indent,
        reserve::{self, Table},
        walk::{
            Interpolations, ParentedCollector, ParentedProbe, walk_parented_arguments,
            walk_parented_expr, walk_parented_exprs,
        },
    },
    rules::{
        Rule, RuleId,
        prefer_fstring::PreferFstring,
        reflow_calls::{Reach, ReflowCalls, Seat},
    },
    source::Source,
};

mod render;
mod spine;

use spine::Chain;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct StackMethodChains {
    code_line_length: usize,
    fstrings: PreferFstring,
    max_links: Option<usize>,
    max_shift: MaxShift,
    reflow_calls: ReflowCalls,
    rejoin: fracture::Settings<'static>,
    reservations: reserve::Reservations,
}

impl StackMethodChains {
    pub(crate) const MESSAGE: &'static str = "break a long method chain to one link per line";

    pub(crate) const PRESERVES_BINDINGS: bool = false;

    pub(crate) const PRESERVES_TREE: bool = true;

    pub(crate) fn from_config(config: &Config) -> Self {
        let rules = &config.rules.stack_method_chains;
        Self {
            code_line_length: config.code_width(),
            fstrings: config.fstrings(),
            max_links: rules.max_links.cap(),
            max_shift: rules.max_shift,
            reflow_calls: config.call_seating(),
            rejoin: config.fracture_settings(),
            reservations: config.equals_reservations(),
        }
    }

    /// Walks `source` for the break each over-long or over-count chain
    /// needs, one group per chain, the walk [`Source::chain_breaks`]
    /// holds.
    pub(crate) fn breaks(&self, source: &Source) -> Vec<Vec<Edit>> {
        let mut breaker = Breaker {
            cap: self.max_links,
            code_line_length: self.code_line_length,
            edits: Vec::new(),
            fstrings: self.fstrings,
            max_shift: self.max_shift,
            reflow_calls: &self.reflow_calls,
            rejoin: self.rejoin,
            reservations: reserve::Lazy::new(source, &self.reservations),
            rewrites: OnceCell::new(),
            source,
            targets: OnceCell::new(),
        };
        walk_parented_exprs(source.ast(), &mut breaker);
        singleton_groups(breaker.edits)
    }
}

impl Rule for StackMethodChains {
    fn apply(&self, source: &Source) -> Vec<Vec<Edit>> {
        source.chain_breaks(self).into_owned()
    }

    /// The groups the walk reports where it seats each chain from the
    /// call seating as the source writes it, which differs from the one
    /// the fold reads where `reflow-calls` measured a callee rejoined.
    /// `None` where no seating held that measure.
    fn as_written(&self, source: &Source) -> Option<Vec<Vec<Edit>>> {
        source
            .holds_written_call_seating(&self.reflow_calls)
            .then(|| {
                Self {
                    reflow_calls: self.reflow_calls.reading_written(),
                    ..self.clone()
                }
                .breaks(source)
            })
    }

    fn id(&self) -> RuleId {
        Self::SLUG
    }
}

/// Emits the break edit each over-long or over-count chain needs as the
/// parent-tracking walk reaches it. `rewrites` holds the f-string
/// rewrites `prefer-fstring` forecasts over the source, and
/// `reflow_calls` the rule whose walk over the source seats each call,
/// read from the source's table the first time a chain asks.
struct Breaker<'a> {
    cap: Option<usize>,
    code_line_length: usize,
    edits: Vec<Edit>,
    fstrings: PreferFstring,
    max_shift: MaxShift,
    reflow_calls: &'a ReflowCalls,
    rejoin: fracture::Settings<'static>,
    reservations: reserve::Lazy<'a>,
    rewrites: OnceCell<Cow<'a, [Edit]>>,
    source: &'a Source,
    targets: OnceCell<CallTargets<'a>>,
}

impl<'a> Breaker<'a> {
    /// Fracture settings bound to this module's call targets, walked
    /// lazily on the first candidate chain.
    fn rejoin(&self) -> fracture::Settings<'_> {
        self.rejoin
            .against(self.targets.get_or_init(|| module_call_params(self.source)))
    }

    /// Forecast `prefer-fstring` rewrites over `self.source`, walked
    /// lazily once a two-link chain exists.
    fn rewrites(&self) -> &[Edit] {
        self.rewrites
            .get_or_init(|| self.source.fstring_rewrites(self.fstrings))
    }

    /// The text breaking `chain` across lines where it trips from `seat`,
    /// its rows written at the seat's indent, `range` covering the grouping
    /// pair the source already carries, or `None` where neither trigger
    /// fires or a comment or a line-spanning segment holds the shape.
    fn broken(
        &self,
        expr: &'a Expr,
        chain: &Chain<'a>,
        range: TextRange,
        seat: Seat,
    ) -> Option<String> {
        if !self
            .source
            .comment_ranges()
            .comments_in_range(range)
            .is_empty()
        {
            return None;
        }
        let joins = self.rejoin().joins(self.source, expr);
        if chain.spans_lines(self.source, &joins)
            || !self.trips(chain, seat.column + seat.tail, &joins)
        {
            return None;
        }
        let text = render::broken(
            self.source,
            chain,
            seat.indent,
            self.hang(chain),
            |segment, column, indent| {
                let seat = Seat {
                    column: column.saturating_add_signed(seat.line_shift),
                    indent,
                    tail: 0,
                    ..seat
                };
                self.segment(chain, segment, seat, &joins)
            },
        );
        Some(text)
    }

    /// The columns each link's dot hangs past the head's indent, `None`
    /// where the receiver runs wider than `max_shift` allows and the
    /// chain takes the full split.
    fn hang(&self, chain: &Chain) -> Option<usize> {
        let shift = chain.receiver_width(self.source, self.rewrites());
        match self.max_shift {
            MaxShift::Cap(cap) => (shift <= cap.get()).then_some(shift),
            MaxShift::NoShift => None,
            MaxShift::Unlimited => Some(shift),
        }
    }

    /// The outermost chains inside `chain`'s receiver, or inside the
    /// argument list of its link at `segment` less one, each with the
    /// node enclosing it.
    fn nested(
        &self,
        chain: &Chain<'a>,
        segment: usize,
    ) -> Vec<(&'a Expr, AnyNodeRef<'a>, Chain<'a>)> {
        let (source, rewrites) = (self.source, self.rewrites());
        let mut nested = ParentedCollector::new(
            Interpolations::Skip,
            TraversalSignal::Skip,
            |expr: &'a Expr, parent| {
                outermost_chain(source, rewrites, expr, parent).map(|chain| (expr, parent, chain))
            },
        );
        match segment.checked_sub(1) {
            None => walk_parented_expr(
                chain.receiver,
                chain.calls[0].func.as_ref().into(),
                &mut nested,
            ),
            Some(link) => walk_parented_arguments(chain.calls[link], &mut nested),
        }
        nested.found
    }

    /// The seat a chain is measured from, `expr` being the expression that
    /// opens it and `range` the span holding it. That is the seat
    /// `reflow_calls` records for `expr` where `range` opens on the chain's
    /// own row inside an argument list among `ancestors`, and otherwise the
    /// column `range` lands at on a row at its source indent, with no move
    /// and no trailing text.
    fn placed(&self, expr: &Expr, range: TextRange, ancestors: &[AnyNodeRef]) -> Seat {
        if self.rejoin.closes()
            && self.source.same_line(range.start(), expr.start())
            && ancestors
                .iter()
                .any(|node| matches!(node, AnyNodeRef::Arguments(_)))
            && let Some(seat) = self.reflow_calls.seat(self.source, expr.range())
        {
            return seat;
        }
        let column = if memchr(
            b'=',
            self.source
                .slice(self.source.logical_line_start(range.start()))
                .as_bytes(),
        )
        .is_none()
        {
            self.source.column_of(range.start())
        } else {
            self.reservations
                .table()
                .column_in(self.source, range.start())
        };
        Seat {
            column,
            indent: self.source.line_indent_width(range.start()),
            line_shift: 0,
            tail: 0,
        }
    }

    /// The span the `reflow_calls` walk over `chain`'s segment at
    /// `segment` covers once the segment lands at `seat`: a link's argument
    /// list, or the receiver with the first link's settled width trailing
    /// it where the links hang, since the head row holds both.
    fn reach(
        &self,
        chain: &Chain<'a>,
        segment: usize,
        seat: Seat,
        joins: &fracture::Joins,
    ) -> Reach<'a> {
        match segment.checked_sub(1) {
            None => {
                let tail = if self.hang(chain).is_some() {
                    display_width(&joins.settled(self.source, chain.links[0]))
                } else {
                    0
                };
                Reach::Expr {
                    expr: chain.receiver,
                    region: chain.receiver_range,
                    seat: Seat { tail, ..seat },
                }
            }
            Some(link) => Reach::Arguments {
                call: chain.calls[link],
                region: chain.links[link],
                seat,
            },
        }
    }

    /// `chain`'s segment at `segment`, settled and measured from the
    /// seat's column on a row written at its indent, the receiver at
    /// index zero and each link after it, every chain inside it broken
    /// where it trips from the column it lands at. Where the settled row
    /// overflows the budget, `reflow_calls` explodes the argument list,
    /// so a nested chain trips from where the walk over the landed segment
    /// seats it, and where that walk seats it nowhere, one that fits one
    /// indent step past the row stays joined and one that trips even there
    /// breaks from the column the joined row reaches. A chain inside an
    /// interpolation that walk leaves for `prefer-fstring` stays joined.
    /// Every column it measures sits the seat's `line_shift` past the one
    /// its row is written at, where the later move carries it.
    fn segment(
        &self,
        chain: &Chain<'a>,
        segment: usize,
        seat: Seat,
        joins: &fracture::Joins,
    ) -> String {
        let range = segment
            .checked_sub(1)
            .map_or(chain.receiver_range, |link| chain.links[link]);
        let explodes = self.rejoin.closes()
            && seat.column + display_width(&joins.settled(self.source, range))
                > self.code_line_length;
        let walked = OnceCell::new();
        let landed = || {
            walked.get_or_init(|| {
                self.reflow_calls
                    .recorded(self.source, self.reach(chain, segment, seat, joins))
            })
        };
        let mut out = String::new();
        let mut cursor = range.start();
        for (expr, parent, nested) in self.nested(chain, segment) {
            let nested_range = self.source.paren_aware_range(expr.into(), parent);
            out.push_str(&joins.settled(self.source, TextRange::new(cursor, nested_range.start())));
            let landed_seat = explodes.then(|| landed().seat(expr.range())).flatten();
            let seated = explodes
                && landed_seat.is_none()
                && !self.trips(
                    &nested,
                    item_indent(seat.indent).saturating_add_signed(seat.line_shift),
                    joins,
                );
            let converts = || {
                self.reflow_calls.forecasts(self.source, expr.range())
                    && landed().converts(expr.range())
            };
            let nested_seat = landed_seat.map_or_else(
                || Seat {
                    column: end_column(&out, seat.column),
                    ..seat
                },
                |landed| Seat {
                    column: landed.column,
                    tail: landed.tail,
                    ..seat
                },
            );
            match self
                .broken(expr, &nested, nested_range, nested_seat)
                .filter(|_| !seated && !converts())
            {
                Some(text) => out.push_str(&text),
                None => out.push_str(&joins.settled(self.source, nested_range)),
            }
            cursor = nested_range.end();
        }
        out.push_str(&joins.settled(self.source, TextRange::new(cursor, range.end())));
        out
    }

    /// True when `chain` carries more links than the cap allows or reads
    /// past `code_line_length` settled onto a row from `column`.
    fn trips(&self, chain: &Chain, column: usize, joins: &fracture::Joins) -> bool {
        self.cap.is_some_and(|cap| chain.links.len() > cap)
            || column + chain.width(self.source, joins) > self.code_line_length
    }
}

impl<'a> ParentedProbe<'a> for Breaker<'a> {
    const INTERPOLATIONS: Interpolations = Interpolations::Skip;

    fn probe(
        &mut self,
        expr: &'a Expr,
        parent: AnyNodeRef<'a>,
        ancestors: &[AnyNodeRef<'a>],
    ) -> TraversalSignal {
        if matches!(
            parent,
            AnyNodeRef::ExprAttribute(_) | AnyNodeRef::ExprCall(_)
        ) {
            return TraversalSignal::Traverse;
        }
        let links = Chain::link_count(expr);
        if links < 2 {
            return TraversalSignal::Traverse;
        }
        let range = self.source.paren_aware_range(expr.into(), parent);
        if !self
            .source
            .comment_ranges()
            .comments_in_range(range)
            .is_empty()
        {
            return TraversalSignal::Traverse;
        }
        if self.cap.is_none_or(|cap| links <= cap) && !self.source.contains_line_break(range) {
            let logical_start = self.source.logical_line_start(range.start());
            let has_equals = memchr(b'=', self.source.slice(logical_start).as_bytes()).is_some();
            let range_width = display_width(self.source.slice(range));
            let arg_depth = ancestors
                .iter()
                .filter(|node| matches!(node, AnyNodeRef::Arguments(_)))
                .count();
            if arg_depth == 0 {
                let column = if has_equals {
                    self.reservations
                        .table()
                        .column_in(self.source, range.start())
                } else {
                    self.source.column_of(range.start())
                };
                if column + range_width <= self.code_line_length {
                    return TraversalSignal::Traverse;
                }
            } else if !has_equals {
                let logical_line = TextRange::new(
                    logical_start.start(),
                    self.source.logical_line_tail(range.end()).end(),
                );
                if !self.source.contains_line_break(logical_line) {
                    let line_end = self.source.text().line_end(range.end());
                    let tail =
                        display_width(self.source.slice(TextRange::new(range.end(), line_end)));
                    let max_col = self.source.column_of(range.start()) + 4 * arg_depth;
                    if max_col + range_width + tail < self.code_line_length {
                        return TraversalSignal::Traverse;
                    }
                }
            }
        }
        let Some(chain) = Chain::of(self.source, expr, self.rewrites()) else {
            return TraversalSignal::Traverse;
        };
        if self.reflow_calls.converts(self.source, expr.range()) {
            return TraversalSignal::Skip;
        }
        let Some(edit) = self
            .broken(expr, &chain, range, self.placed(expr, range, ancestors))
            .and_then(|text| narrowed_replacement(self.source, range, text))
        else {
            return TraversalSignal::Traverse;
        };
        insert_edit(&mut self.edits, edit);
        TraversalSignal::Skip
    }
}

/// The chain `expr` opens, read through the forecast `rewrites`, `None`
/// where it opens none or where `parent`, an attribute's value or a
/// call's callee, already places it on the spine of a longer chain.
fn outermost_chain<'a>(
    source: &Source,
    rewrites: &[Edit],
    expr: &'a Expr,
    parent: AnyNodeRef,
) -> Option<Chain<'a>> {
    if matches!(
        parent,
        AnyNodeRef::ExprAttribute(_) | AnyNodeRef::ExprCall(_)
    ) {
        return None;
    }
    Chain::of(source, expr, rewrites)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{pipeline::Pipeline, testing::parse};

    #[test]
    fn parenthesized_chain_inside_call_argument_settles_in_one_pass() {
        let src = "f(x + (aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.b().c()))\n";
        let pipeline = Pipeline::with_filters(
            &Config::default(),
            &[StackMethodChains::SLUG, ReflowCalls::SLUG],
            &[],
        )
        .trips(1);
        let once = pipeline
            .format_once(parse(src))
            .expect("the first trip formats");
        let twice = pipeline
            .format_once(parse(once.text()))
            .expect("the second trip formats");
        assert_eq!(once.text(), twice.text());
    }
}
