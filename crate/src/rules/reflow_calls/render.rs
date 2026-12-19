//! The text an argument list is replaced by, either exploded one
//! argument per line or rejoined onto one row, with a nested call
//! reshaped and a value the source wrote across rows re-indented to the
//! keyword column in the same pass.

use ruff_python_ast::{
    ArgOrKeyword, Arguments, Expr, ExprCall, visitor::source_order::SourceOrderVisitor,
};
use ruff_source_file::LineRanges;
use ruff_text_size::{Ranged, TextRange, TextSize};

use super::{Exploder, Seat, woven};
use crate::primitives::{
    binding::sequence_elts,
    call_keywords::{CallKeywords, keyword_args, resolve_call_params},
    edit::{apply_inline_edits, insert_edit, narrowed_replacement},
    inline::{
        display_width, end_column, opening_width, settled_slice_width, settled_width, spans_rows,
    },
    layout::{Separator, explode_parens, is_fractured, item_indent},
    slots::starting_within,
    travel::{
        Landing, Travel, block_shift, shifted_beside_written, shifted_block, spans_a_string_part,
    },
};

/// Where an exploded argument's value lands: the column a later
/// alignment settles it at, if any, the indent of the row it opens
/// on, and the columns following it on the row.
#[derive(Clone, Copy)]
struct Slot {
    aligned: Option<usize>,
    indent: usize,
    tail: usize,
}

impl<'a> Exploder<'a> {
    /// The move [`block_shift`] reads for the continuation rows of
    /// `rendered`, the text of the argument opening at `start` with
    /// head `head`, when the argument lands at `indent`. `None` where
    /// the argument holds no continuation row, or where a row-spanning
    /// string part inside `value` holds the whole argument, whose
    /// interior a move would pad.
    fn argument_shift(
        &self,
        value: &Expr,
        rendered: &str,
        head: &str,
        start: TextSize,
        indent: usize,
    ) -> Option<Travel> {
        if spans_a_string_part(self.source, value) {
            return None;
        }
        let landing = Landing {
            column: end_column(head, indent),
            indent,
            item: start,
        };
        block_shift(self.source, rendered, &[], value.start(), landing)
    }

    /// True where an expandable literal opening earlier on the row than
    /// `offset` explodes, which relays the row's overflow to that
    /// literal and leaves the later ones in place. A literal inside a
    /// forecast f-string rewrite holds its row and relays nothing.
    fn earlier_literal_explodes(&self, offset: TextSize) -> bool {
        let row = TextRange::new(self.source.text().line_start(offset), offset);
        starting_within(self.source.expandable_literals(), row, Ranged::start).any(|literal| {
            !self.one_row.rewritten(literal.start()) && self.literal_explodes(*literal)
        })
    }

    /// Renders `count` arguments one per line at `indent` through
    /// `render`, closing each row under the trailing-comma policy over
    /// `arguments`. `render` receives the row index, the item indent,
    /// and the separator width charged against the row, one column for
    /// every row a comma closes and, where `moves` forecasts a later
    /// sort, for the row the sort leaves anywhere but last.
    fn explode_items(
        &self,
        arguments: &Arguments,
        indent: usize,
        count: usize,
        moves: impl Fn(usize) -> Option<bool>,
        render: impl Fn(&mut String, usize, usize, usize),
    ) -> String {
        let item_indent = item_indent(indent);
        let trailing = self.source.trailing_comma(arguments.range()).is_some();
        explode_parens(
            self.source.newline_str(),
            indent,
            count,
            |out, i| {
                let closes = moves(i).unwrap_or(i + 1 < count);
                render(out, i, item_indent, usize::from(trailing || closes));
            },
            Separator::comma(trailing),
        )
    }

    /// Renders each of `keywords`'s arguments as `name=value` one per
    /// line at `indent`, re-exploding a nested call and re-indenting a
    /// row-spanning value through [`Self::render_value`]. Every keyword
    /// lands alone on its row and so takes the buffer `align-equals`
    /// places around its `=`, leaving each value measured from the
    /// column that buffer settles it at.
    fn explode_keywords(
        &self,
        keywords: &CallKeywords<'a>,
        call: &ExprCall,
        indent: usize,
    ) -> String {
        let arguments = &call.arguments;
        let last = self.reorders.sorted_last_keyword(
            self.source,
            call,
            keywords.args.iter().map(|arg| (arg.name, arg.value)),
        );
        self.explode_items(
            arguments,
            indent,
            keywords.args.len(),
            |i| last.map(|last| last != i),
            |out, i, item_indent, tail| {
                let arg = &keywords.args[i];
                let slot = self.slot(Some(arg.name), item_indent, tail);
                self.render_value(out, arg.value, &arg.rendered, arg.start, slot);
            },
        )
    }

    /// Renders `call`'s arguments verbatim in source order, one per line
    /// at `indent`, the fallback for a call that cannot take keyword
    /// form. A nested call or row-spanning value still resolves through
    /// [`Self::render_value`], and a keyword's value measures from the
    /// column the `align-equals` buffer settles it at. An argument whose
    /// text spans rows renders from the range of the grouping pair
    /// holding those rows together, recovered against the list and
    /// covered with the argument's own range so a keyword keeps its
    /// `name=` head.
    fn explode_source_order(&self, call: &'a ExprCall, indent: usize) -> String {
        let args: Vec<ArgOrKeyword> = call.arguments.iter_source_order().collect();
        let last = self
            .reorders
            .sorted_last(self.source, (&call.arguments).into(), call.into());
        self.explode_items(
            &call.arguments,
            indent,
            args.len(),
            |i| last.map(|last| !last.contains_range(args[i].range())),
            |out, i, item_indent, tail| {
                let value = args[i].value();
                let range = if self.source.contains_line_break(value.range()) {
                    args[i].range().cover(
                        self.source
                            .paren_aware_range(value.into(), (&call.arguments).into()),
                    )
                } else {
                    args[i].range()
                };
                let name = args[i]
                    .as_keyword()
                    .and_then(|keyword| keyword.arg.as_deref());
                let slot = self.slot(name, item_indent, tail);
                self.render_value(out, value, self.source.slice(range), range.start(), slot);
            },
        )
    }

    /// The offset of the first opening bracket inside `range` that
    /// opens a construct a later pass lays out across rows: the `(` of
    /// an argument list this rule can explode, or the bracket of a
    /// literal `reflow-collections` expands where no literal earlier on
    /// the row explodes first. A bracket inside a forecast f-string
    /// rewrite holds its row, as does any other bracket.
    fn first_breaking_opener(&self, range: TextRange) -> Option<TextSize> {
        let call = starting_within(self.source.explodable_arguments(), range, Ranged::start)
            .map(Ranged::start)
            .find(|&start| !self.one_row.rewritten(start));
        let ahead = TextRange::new(range.start(), call.unwrap_or(range.end()));
        let literal = starting_within(self.source.expandable_literals(), ahead, Ranged::start)
            .map(Ranged::start)
            .find(|&start| {
                self.one_row.expands_literals()
                    && !self.one_row.rewritten(start)
                    && !self.earlier_literal_explodes(start)
            });
        literal.or(call)
    }

    /// True where the expand fires on the literal at `range`: one
    /// already written across rows, or one whose settled width overflows
    /// from the column it sits at with its own row tail, read per
    /// [`Settings::row_tail`](crate::primitives::one_row::Settings::row_tail).
    fn literal_explodes(&self, range: TextRange) -> bool {
        if self.source.contains_line_break(range) {
            return true;
        }
        let column = self.source.column_of(range.start());
        let width = self.settled_slice_width(range);
        let tail = self
            .one_row
            .row_tail(self.source, self.padding, range.end());
        !self.one_row.fits(column + width + tail)
    }

    /// Appends `rendered`, the text of the argument opening at `start`,
    /// to `out`, its nested calls reshaped and its continuation rows
    /// moved by whatever [`Self::argument_shift`] reads, a grouping
    /// pair around the value moving with the rest. `slot.aligned` is
    /// the column a later alignment settles the value at, and the
    /// pair's closer joins `slot.tail` on the value's last row.
    fn render_value(
        &self,
        out: &mut String,
        value: &'a Expr,
        rendered: &str,
        start: TextSize,
        slot: Slot,
    ) {
        let slice = self.source.slice(value.range());
        let (head, tail) = rendered
            .rsplit_once(slice)
            .expect("a rendered argument carries its value's source text");
        let settled = slot.aligned.map_or_else(
            || end_column(head, slot.indent),
            |column| column + usize::from(head.ends_with('(')),
        );
        // Only the tail's opening row closes the value's last row, a pair
        // closing on a later row taking the row's comma with it.
        let appended = if spans_rows(tail) {
            opening_width(tail)
        } else {
            display_width(tail) + slot.tail
        };
        // A value opening its own row below the pair's opener drops an
        // exploded closer to that row's indent rather than the argument's.
        let opens_own_row = spans_rows(head);
        let opening_indent = if opens_own_row {
            end_column(head, slot.indent)
        } else {
            slot.indent
        };
        let Some(travel) = self.argument_shift(value, rendered, head, start, slot.indent) else {
            let column = settled.saturating_add_signed(self.line_shift);
            out.push_str(head);
            let nested = self.nested_walk(
                value,
                Some(opening_indent),
                column,
                self.line_shift,
                appended,
            );
            out.push_str(&apply_inline_edits(
                self.source,
                value.range(),
                &nested.edits,
            ));
            out.push_str(tail);
            return;
        };
        let shift = self.line_shift + travel.rows;
        // The value opens on the argument's own row while the head holds
        // no break, and on a row the move carries otherwise.
        let opening_shift = if opens_own_row {
            shift
        } else {
            self.line_shift
        };
        let column = settled.saturating_add_signed(opening_shift);
        // The nested walk writes its rows where the source wrote them,
        // so the move below carries its exploded closer to `indent`, a
        // row the move also carries rendering at its source column.
        let landing = if opens_own_row {
            opening_indent
        } else {
            opening_indent.saturating_add_signed(-travel.rows)
        };
        let nested = self.nested_walk(value, Some(landing), column, shift, appended);
        // A move farther than the indent the value lands at leaves no
        // column to write the calls opening on its row at before it, so
        // their rows move by that indent alone.
        if !opens_own_row
            && travel.rows > 0
            && travel.rows.cast_unsigned() > opening_indent
            && let Some((reshaped, written)) =
                woven(self.source, value.range(), &nested.edits, &nested.opening)
        {
            let written: Vec<_> = written
                .iter()
                .map(|&(lo, hi)| (lo + head.len(), hi + head.len()))
                .collect();
            out.push_str(&shifted_beside_written(
                &format!("{head}{reshaped}{tail}"),
                travel,
                &written,
                opening_indent,
            ));
            return;
        }
        let reshaped = apply_inline_edits(self.source, value.range(), &nested.edits);
        out.push_str(&shifted_block(&format!("{head}{reshaped}{tail}"), travel));
    }

    /// The walk over `value` with every call inside it exploded, its
    /// opening line placed at `column`, every later line moving by
    /// `line_shift`, `tail` columns following its last row, and an
    /// exploded closing `)` dropping to `indent` or to its own source line
    /// where `indent` is `None`.
    fn nested_walk(
        &self,
        value: &'a Expr,
        indent: Option<usize>,
        column: usize,
        line_shift: isize,
        tail: usize,
    ) -> Self {
        let mut nested = Exploder {
            edits: Vec::new(),
            indent,
            line_shift,
            opening: Vec::new(),
            opening_shift: None,
            origin_column: column,
            region: value.range(),
            tail,
            ..*self
        };
        nested.visit_expr(value);
        nested
    }

    /// The slot an argument lands in at `indent` with `tail` columns
    /// closing its row, a keyword `name` measuring its value from the
    /// column the `align-equals` buffer settles it at.
    fn slot(&self, name: Option<&str>, indent: usize, tail: usize) -> Slot {
        Slot {
            aligned: name.and_then(|name| {
                self.reservations
                    .table()
                    .keyword_value_column(indent, display_width(name))
            }),
            indent,
            tail,
        }
    }

    /// The width `arguments` takes on its row, which is the
    /// [`form_width`](crate::primitives::one_row::Settings::form_width)
    /// of `form` for a list written across rows and the settled width of
    /// the source slice for one already on a single row, whose spacing
    /// stays as the author wrote it less the padding
    /// `strip-stranded-padding` drops from it, with the edits
    /// `align-colons` writes inside a dict there applied.
    fn written_width(&self, arguments: &Arguments, form: &str) -> usize {
        if self.source.contains_line_break(arguments.range()) {
            self.one_row
                .form_width(self.source, form, arguments.range())
        } else {
            self.settled_slice_width(arguments.range())
        }
    }

    /// Returns the exploded `(...)` text for `call` when the count or
    /// length trigger fires, the closing `)` landing at the indent
    /// [`Self::indent_for`] reads and the length trigger measured from
    /// `column`. A keyword-expressible call renders one keyword per
    /// line, any other call renders positionally under the length
    /// trigger alone, and where no trigger fires a fractured list
    /// rejoins onto one line through the same one-row form. Returns
    /// `None` where `reflow-calls` is off or
    /// [`Source::explodable_arguments`](crate::source::Source::explodable_arguments)
    /// leaves the list out.
    pub(super) fn explode_args(&self, call: &'a ExprCall, column: usize) -> Option<String> {
        let arguments = &call.arguments;
        if !self.one_row.explodes_arguments(self.source, arguments) {
            return None;
        }
        let count_trips = self.one_row.count_explodes(self.source, call);
        let tail = self.row_tail(arguments.end());
        let form = self
            .one_row
            .arguments_form(self.source, arguments)
            .filter(|form| {
                self.one_row
                    .fits(column + self.written_width(arguments, form) + tail)
            });
        let length_trips = form.is_none();
        // The filter above already fit the joined row, leaving only the
        // fracture question.
        if !count_trips && let Some(form) = form {
            return is_fractured(self.source, arguments.range()).then_some(form);
        }
        let indent = self.indent_for(arguments.start());
        match keyword_args(self.source, call, resolve_call_params(call, self.targets)) {
            Some(keywords) if !keywords.has_posonly_prefix => {
                Some(self.explode_keywords(&keywords, call, indent))
            }
            // A call that cannot take keyword form explodes positionally
            // on the length trigger alone, so the count trigger leaves
            // such calls inline.
            _ => length_trips.then(|| self.explode_source_order(call, indent)),
        }
    }

    /// Relocates this walk to answer for `region` once it lands at
    /// `seat`, an exploded closing bracket dropping to the seat's indent
    /// and each literal `reflow-collections` expands later seating its
    /// elements.
    pub(super) fn landed(self, region: TextRange, seat: Seat) -> Self {
        Self {
            indent: Some(seat.indent),
            line_shift: seat.line_shift,
            opening_shift: None,
            origin_column: seat.column,
            region,
            seats_elements: true,
            tail: seat.tail,
            ..self
        }
    }

    /// Walks each element of `literal`, a list or tuple
    /// `reflow-collections` expands later, from where that expansion
    /// writes it, one indent step past the row `literal` opens on with no
    /// trailing text, recording into `seating` the seat of each call and
    /// attribute access inside. The walk emits no edit and runs only in
    /// a landed walk that records a seating.
    pub(super) fn seat_elements(&self, literal: &'a Expr) {
        let (Some(_), true, Some(elements)) =
            (self.seating, self.seats_elements, sequence_elts(literal))
        else {
            return;
        };
        let indent = item_indent(self.indent_for(literal.start()));
        for element in elements {
            let mut walk = Exploder {
                edits: Vec::new(),
                indent: Some(indent),
                opening: Vec::new(),
                opening_shift: None,
                origin_column: indent.saturating_add_signed(self.line_shift),
                region: element.range(),
                tail: 0,
                ..*self
            };
            walk.visit_expr(element);
        }
    }

    /// Explodes `call`'s argument list where a trigger fires from the
    /// column its `(` reaches, and otherwise walks each argument.
    pub(super) fn lay_out_arguments(&mut self, call: &'a ExprCall) {
        let column = self.open_paren_column(call);
        // The rendered list already carries every nested reshape, so the
        // arguments go unwalked.
        let opens_region_row = self.opens_region_row(call.arguments.start());
        let text = match self.opening_shift {
            Some(line_shift) if opens_region_row => Exploder {
                edits: self.edits.clone(),
                line_shift,
                opening: Vec::new(),
                ..*self
            }
            .explode_args(call, column),
            _ => self.explode_args(call, column),
        };
        if let Some(text) = text {
            if opens_region_row {
                self.opening.push(call.arguments.range());
            }
            self.replace(call.arguments.range(), text);
            return;
        }
        self.visit_arguments(&call.arguments);
    }

    /// Replaces the text over `range` with `text`, narrowed to the span
    /// that differs, keeping the edits sorted by start.
    pub(super) fn replace(&mut self, range: TextRange, text: String) {
        if let Some(edit) = narrowed_replacement(self.source, range, text) {
            insert_edit(&mut self.edits, edit);
        }
    }

    /// The columns trailing this call on its row: the code to the end
    /// of the physical row, or to the region's end plus the columns the
    /// enclosing text writes there where the region closes first, a
    /// trailing comment closing the measure either way. A tail holding
    /// a bracket a later rule can break at is charged only through that
    /// bracket, since exploding the construct it opens ends the row
    /// there, whereas a tail holding none is charged whole. Each forecast
    /// f-string rewrite in the charged text reads at the width of its
    /// f-string.
    pub(super) fn row_tail(&self, end: TextSize) -> usize {
        let row_end = self.source.row_tail(end).end();
        let clipped = self.region.end() <= row_end;
        let tail = TextRange::new(end, row_end.min(self.region.end()));
        if let Some(offset) = self.first_breaking_opener(tail) {
            let through = TextRange::new(end, offset + TextSize::from(1));
            return self.one_row.slice_width(self.source, through);
        }
        let written = self.settled_width(tail, self.source.tail_width(tail));
        if clipped {
            written + self.tail
        } else {
            written
        }
    }

    /// `range`'s display width less the padding `strip-stranded-padding`
    /// drops inside it, with the edits `align-colons` writes inside a
    /// dict there applied and each forecast rewrite it covers whole
    /// measured at its f-string width.
    pub(super) fn settled_slice_width(&self, range: TextRange) -> usize {
        settled_slice_width(self.source, self.padding, range)
    }

    /// `width`, the display width `range` was measured at, less the
    /// padding `strip-stranded-padding` drops inside `range`, with the
    /// edits `align-colons` writes inside a dict there applied and each
    /// forecast rewrite it covers whole measured at its f-string width.
    pub(super) fn settled_width(&self, range: TextRange, width: usize) -> usize {
        settled_width(self.source, self.padding, range, width)
    }
}
