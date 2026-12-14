//! The columns and layouts the walk measures: where a call's `(` lands
//! once the walk's earlier edits place the text ahead of it, the indent
//! an exploded closing bracket drops to, whether a literal holding a
//! call is one `reflow-collections` expands once its row lands, whether
//! an interpolation holding a call is one `prefer-fstring` converts
//! there, the seat of each call and attribute access inside a relocated
//! region, and the layout a construct takes where it lands there.

use std::borrow::Cow;

use ruff_python_ast::{AnyNodeRef, Expr, ExprCall, token::TokenKind};
use ruff_source_file::LineRanges;
use ruff_text_size::{Ranged, TextRange, TextSize};

use super::{CollectionLayout, Exploder, Seat};
use crate::primitives::{
    edit::{apply_inline_edits, placed_head},
    inline::{display_width, indent_width, last_line, settled_head_column, spans_rows},
    layout::is_fractured,
    slots::holds_exactly,
    tokens::{is_closer, is_opener},
    travel::{Travel, shifted_block},
};

impl<'a> Exploder<'a> {
    /// The column `offset` reaches once this walk's earlier edits place
    /// the text ahead of it and the padding rule settles its row, a row
    /// past the region's opening one moved by `line_shift`. In a module
    /// walk, a `reserved` offset the walk's edits leave on the row the
    /// source writes it on starts from the column `align_equals` shifts
    /// that row to.
    fn placed_column(&self, offset: TextSize, reserved: bool) -> usize {
        let placed = placed_head(self.source, &self.edits, offset, self.region.start());
        let mut column = settled_head_column(
            self.source,
            self.padding,
            &placed,
            offset,
            self.origin_column,
        );
        if spans_rows(&placed) {
            column = column.saturating_add_signed(self.line_shift);
        }
        if self.indent.is_some() || !reserved {
            return column;
        }
        self.reservations
            .table()
            .column_under(self.source, &self.edits, offset, column)
    }

    /// An offset on the row whose indent the row carrying `offset`
    /// settles to: the row carrying the outermost opener among the
    /// brackets open at the row's start that close ahead of `offset`,
    /// read again from that row, or `offset` itself where none does.
    /// One pass back along the logical line carries the closers a row
    /// leaves unmatched into the rows above it and stops at the first
    /// earlier row reached with none pending.
    fn settled_row_anchor(&self, offset: TextSize) -> TextSize {
        let text = self.source.text();
        let mut anchor = offset;
        let mut row_start = text.line_start(offset);
        let mut pending = 0_usize;
        let before = self.source.tokens().before(offset);
        for token in before
            .iter()
            .rev()
            .take_while(|token| token.kind() != TokenKind::Newline)
        {
            if pending == 0 && token.start() < row_start {
                break;
            }
            if is_closer(token.kind()) {
                pending += 1;
            } else if is_opener(token.kind()) && pending > 0 {
                pending -= 1;
                if pending == 0 && token.start() < row_start {
                    anchor = token.start();
                    row_start = text.line_start(anchor);
                }
            }
        }
        anchor
    }

    /// True where `prefer-fstring` converts the interpolation holding
    /// `expr`, meaning a forecast rewrite covers `expr` and the tokens it
    /// touches fit, once rewritten, from the column this walk places them
    /// at with the columns trailing them on their row. A rewrite reaching
    /// outside this walk's region reads as one that does not convert,
    /// since the walk that placed the region measured it already and
    /// descended into it.
    pub(super) fn converts(&self, expr: &Expr) -> bool {
        let tokens = self.source.tokens();
        self.one_row
            .rewrite_covering(expr.range())
            .map(|rewrite| {
                TextRange::new(
                    tokens.token_range(rewrite.start()).start(),
                    tokens.token_range(rewrite.end()).end(),
                )
            })
            .filter(|replaced| self.region.contains_range(*replaced))
            .is_some_and(|replaced| {
                let column = self.placed_column(replaced.start(), true);
                let width = self.settled_slice_width(replaced);
                self.one_row
                    .fits(column + width + self.row_tail(replaced.end()))
            })
    }

    /// True where `reflow-collections` expands `literal` once its row
    /// lands, per [`Settings::expands`](crate::primitives::one_row::Settings::expands),
    /// leaving every call inside to the reshape that rule runs where the
    /// entries land.
    pub(super) fn expands_later(&self, literal: &Expr) -> bool {
        if !self.one_row.expands_literals()
            || !holds_exactly(self.source.expandable_literals(), literal.range())
        {
            return false;
        }
        let column = self.placed_column(literal.start(), true);
        let tail = self.row_tail(literal.end());
        self.one_row
            .rejoined(self.source, literal, literal.into(), column, tail)
            .is_none()
            && self.one_row.expands(
                self.source,
                literal,
                literal.into(),
                column,
                tail,
                self.padding,
            )
    }

    /// True where [`Self::indent_for`] reads this walk's own indent for
    /// `offset`, the row it settles on being the one the region opens on.
    pub(super) fn opens_region_row(&self, offset: TextSize) -> bool {
        let anchor = self.settled_row_anchor(offset).max(self.region.start());
        self.indent.is_some() && self.source.same_line(self.region.start(), anchor)
    }

    /// The indent of the row `offset` settles on, which an exploded
    /// closing bracket drops to where `offset` opens a construct: this
    /// walk's own indent where that row is the one the region opens on,
    /// and otherwise the placed indent of the row
    /// [`Self::settled_row_anchor`] resolves for `offset`.
    pub(super) fn indent_for(&self, offset: TextSize) -> usize {
        if let Some(indent) = self.indent
            && self.opens_region_row(offset)
        {
            return indent;
        }
        let anchor = self.settled_row_anchor(offset).max(self.region.start());
        let placed = placed_head(self.source, &self.edits, anchor, self.region.start());
        indent_width(last_line(&placed))
    }

    /// Returns `expr`'s replacement under `layout` at its [`Self::seat`].
    /// The replacement is measured at the indent its row takes after this
    /// walk's rows move, and written at the indent before that move, so
    /// the move shifts each of its rows into place.
    pub(super) fn laid_out(&self, layout: &dyn CollectionLayout, expr: &Expr) -> Option<String> {
        let seat = self.seat(expr);
        let indent = seat.indent.saturating_add_signed(seat.line_shift);
        let text = layout.laid_out(expr, seat.column, indent, seat.tail)?;
        Some(
            match shifted_block(&text, Travel::rigid(-seat.line_shift)) {
                Cow::Borrowed(_) => text,
                Cow::Owned(moved) => moved,
            },
        )
    }

    /// The column `call`'s `(` reaches once this walk's earlier edits
    /// place the text ahead of it, a call whose rendered callee holds
    /// no break starting from the column `align_equals` shifts its row
    /// to in a module walk. A callee spanning rows takes the column
    /// [`Self::joined_open_paren_column`] reads where it applies.
    pub(super) fn open_paren_column(&self, call: &ExprCall) -> usize {
        let callee = apply_inline_edits(self.source, call.func.range(), &self.edits);
        if spans_rows(&callee)
            && let Some(column) = self.joined_open_paren_column(call)
        {
            return column;
        }
        self.placed_column(call.arguments.start(), !spans_rows(&callee))
    }

    /// The column `call`'s `(` reaches where the only rows its callee
    /// spans lie inside the construct opening the callee's chain, one
    /// `reflow-collections` rejoins onto its row. It sums the column the
    /// chain's start reaches, aligned, the rejoined form, and the one-row
    /// text between that construct and the `(`. Read only for an
    /// argument list written exploded one per row, which this walk keeps
    /// exploded, so the rejoin measures its tail through the `(` as
    /// `reflow-collections` does once this walk lands. `None` where this
    /// walk edited inside the callee, the list sits on one row or is
    /// fractured, the construct stays across rows, or the text after it
    /// spans rows.
    fn joined_open_paren_column(&self, call: &ExprCall) -> Option<usize> {
        let rejoined = self.rejoined?;
        if self.indent.is_some()
            || !self.one_row.joins_literals()
            || !self.source.contains_line_break(call.arguments.range())
            || is_fractured(self.source, call.arguments.range())
            || self
                .edits
                .iter()
                .any(|edit| call.func.range().contains_range(edit.range()))
        {
            return None;
        }
        let mut parent = AnyNodeRef::from(call);
        let mut root: &Expr = &call.func;
        loop {
            let next = match root {
                Expr::Attribute(attribute) => &*attribute.value,
                Expr::Subscript(subscript) => &*subscript.value,
                Expr::Call(inner) => &*inner.func,
                _ => break,
            };
            if !self.source.contains_line_break(next.range()) {
                break;
            }
            parent = AnyNodeRef::from(root);
            root = next;
        }
        let after = TextRange::new(root.end(), call.arguments.start());
        if root.start() != call.func.start() || self.source.contains_line_break(after) {
            return None;
        }
        let start = self.placed_column(root.start(), true);
        let tail = self
            .one_row
            .row_tail(self.source, self.padding, root.end());
        let form = self
            .one_row
            .rejoined(self.source, root, parent, start, tail)?;
        rejoined.set(true);
        Some(start + display_width(&form) + self.settled_slice_width(after))
    }

    /// Where `expr` sits once this walk's earlier edits place the text
    /// ahead of it. Its start reaches the column [`Self::placed_column`]
    /// reads, its row is written at the indent [`Self::indent_for`]
    /// reads, and the columns [`Self::row_tail`] reads trail it on that
    /// row.
    pub(super) fn seat(&self, expr: &Expr) -> Seat {
        let offset = expr.start();
        Seat {
            column: self.placed_column(offset, true),
            indent: self.indent_for(offset),
            line_shift: self.line_shift,
            tail: self.row_tail(expr.end()),
        }
    }
}
