//! Computes padding widths and emits alignment edits for rules that
//! align a shared token across a group of lines. Each rule wraps the
//! `AlignWalker` in `walker` and drives it through the `emit_*`
//! methods, with the grouping, hold, and member-construction machinery
//! in the sibling modules. This root carries the `Member` row and the
//! per-rule `Settings` knobs both of those share. An aligned row
//! carries its settings' buffer between content and the aligned token,
//! one space unless the rule widens it.

use ruff_text_size::{TextRange, TextSize};

use crate::{
    config::MaxShift,
    primitives::{
        comments::Settling, inline::display_width, padding::Stranding, travel::carried_rows,
    },
    rules::RuleId,
    source::Source,
};

mod breaks;
mod emit;
mod grouping;
mod holds;
mod members;
mod walker;
mod widen;

pub(crate) use breaks::{Breakable, Layout, Statement, breaking_columns};
pub(crate) use emit::{
    Extent, comment_slack, forecast_columns, operator_columns, settled_row_width, settled_tail,
    space_padding_edit, written_columns, written_groups,
};
pub(crate) use grouping::{
    Slot, adjacent_member_groups, keyed_line_adjacent_groups, line_adjacent_groups, shared_rows,
};
pub(crate) use holds::{is_alignment_candidate, is_held, retain_unheld};
pub(crate) use members::{
    line_anchored_member, line_anchored_member_at_kind, line_anchored_member_between,
    line_gap_before, parameter_split_groups, range_anchored_member_single_line,
};
pub(crate) use walker::AlignWalker;
pub(crate) use widen::{Widening, Widenings, widening_entries};

/// The columns between an aligned operator's column and the value
/// following it, the operator's own character and the one-space value
/// gap.
pub(crate) const VALUE_OFFSET: usize = 2;

/// One row in an alignment group.
///
/// `gap` is the whitespace ending immediately before the aligned token
/// the rule rewrites, on the source line opening at `line_start`.
/// `baseline` is the display column where the row's left-hand side
/// begins. `width` measures that left-hand side as the source carries
/// it and `settled_width` measures it once an earlier column has
/// padded the content ahead of the gap, so the column math reads the
/// second. `op_width` right-aligns a variable-width operator and stays
/// zero otherwise. `value_gap` runs from just past the operator to the
/// value, `None` where the rule leaves that spacing alone. `end` closes
/// the item the row opens, whose continuation rows past the row move
/// with the value, and sits at the aligned token where the row carries
/// none.
#[derive(Clone, Copy)]
pub(crate) struct Member {
    pub baseline: usize,
    pub end: TextSize,
    pub gap: TextRange,
    pub line_start: TextSize,
    pub op_width: usize,
    pub settled_width: usize,
    pub value_gap: Option<TextRange>,
    pub width: usize,
}

impl Member {
    /// Builds a row a layout rule writes on a line of its own, opening
    /// at `baseline` and `width` wide ahead of its aligned token, its
    /// `gap` and `line_start` left empty.
    fn written(baseline: usize, width: usize) -> Self {
        Self {
            baseline,
            end: TextSize::default(),
            gap: TextRange::default(),
            line_start: TextSize::default(),
            op_width: 0,
            settled_width: width,
            value_gap: None,
            width,
        }
    }

    /// The line range of each continuation row of this member's item
    /// that moves with its value, per [`carried_rows`], empty where the
    /// value opens past its operator's row or the rule leaves the
    /// post-operator gap alone.
    pub(crate) fn carried_rows(self, source: &Source) -> Vec<TextRange> {
        self.rewritten_value_gap(source)
            .filter(|gap| gap.end() < self.end)
            .map_or_else(Vec::new, |gap| {
                carried_rows(source, TextRange::new(gap.end(), self.end), self.baseline)
            })
    }

    /// The post-operator gap an aligned row rewrites to one space,
    /// `None` when the rule leaves that spacing alone or the value
    /// opens on a later line.
    pub(crate) fn rewritten_value_gap(self, source: &Source) -> Option<TextRange> {
        self.value_gap
            .filter(|gap| !source.contains_line_break(*gap))
    }

    /// The rows [`Self::carried_rows`] lists where the value moves
    /// `shift` columns, empty where it stays.
    pub(crate) fn rows_moved_by(self, source: &Source, shift: isize) -> Vec<TextRange> {
        if shift == 0 {
            Vec::new()
        } else {
            self.carried_rows(source)
        }
    }

    /// The token column when this row stands alone, after any `shift`
    /// from an earlier alignment.
    pub(crate) fn singleton_column(self, settings: Settings, shift: isize) -> usize {
        self.baseline + self.settled_width.saturating_add_signed(shift) + settings.suffix_len(1)
    }

    /// This member's alignment slot, bridging the run when its row is
    /// skip-held for `rule` so neighbors align around it.
    pub(crate) fn slot(self, source: &Source, rule: RuleId) -> Slot<Self> {
        if is_held(source, rule, self.line_start) {
            Slot::Bridge
        } else {
            Slot::Member(self)
        }
    }

    /// Returns a copy of `self` whose item closes at `end`, so the
    /// continuation rows its value carries reach that far.
    pub(crate) fn through(mut self, end: TextSize) -> Self {
        self.end = end;
        self
    }

    /// The columns this member's value moves once its gap holds `pad`
    /// spaces and any post-operator gap it rewrites holds one.
    pub(crate) fn value_shift(self, source: &Source, pad: usize) -> isize {
        let width = |gap: TextRange| display_width(source.slice(gap)).cast_signed();
        pad.cast_signed() - width(self.gap)
            + self
                .rewritten_value_gap(source)
                .map_or(0, |gap| 1 - width(gap))
    }

    /// Returns a copy of `self` with `op_width` set to the operator's
    /// display width, opting the member into right-alignment math.
    pub(crate) fn with_op_width(mut self, op_width: usize) -> Self {
        self.op_width = op_width;
        self
    }

    /// Returns a copy of `self` measuring its left-hand side at `width`
    /// for the column math, the width the row carries once an earlier
    /// column has padded the content ahead of the gap.
    pub(crate) fn with_settled_width(mut self, width: usize) -> Self {
        self.settled_width = width;
        self
    }

    /// Returns a copy of `self` carrying the post-operator span an
    /// aligned row rewrites to one space, running from just past the
    /// `op_len`-wide operator to `value_start`.
    pub(crate) fn with_value_gap(mut self, op_len: TextSize, value_start: TextSize) -> Self {
        self.value_gap = Some(TextRange::new(self.gap.end() + op_len, value_start));
        self
    }
}

/// Emission knobs shared by every alignment rule.
///
/// `buffer` is the gap an aligned row holds between its content and the
/// aligned token. `max_shift` caps the run's width spread.
/// `strip_singleton` collapses a size-one group's gap to zero width.
/// `cap` carries the governing line length when the rule resolves
/// within one, so a member whose aligned line would cross it
/// partitions out of the run the way an over-`max_shift` outlier does,
/// unless a layout rule can expand its value and the opening row the
/// expansion leaves fits.
/// `release_heads` lets a group's head row stand down as a singleton
/// where the cap would otherwise strand the row that cut the group,
/// which a rule opts into only where its rows reach their settled width
/// under it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Settings {
    buffer: usize,
    cap: Option<Cap>,
    max_shift: MaxShift,
    release_heads: bool,
    strip_singleton: bool,
}

impl Settings {
    /// Builds alignment settings from `max_shift` with a one-space buffer,
    /// `strip_singleton` off, and no line limit, which a rule then adjusts
    /// through the builder methods below.
    pub(crate) fn aligned(max_shift: MaxShift) -> Self {
        Self {
            buffer: 1,
            cap: None,
            max_shift,
            release_heads: false,
            strip_singleton: false,
        }
    }

    /// Returns the gap width before the aligned token for a group of
    /// `member_count` rows, zero for a stripped singleton and the
    /// settings' buffer otherwise.
    fn suffix_len(self, member_count: usize) -> usize {
        if member_count == 1 && self.strip_singleton {
            0
        } else {
            self.buffer
        }
    }

    /// The gap an aligned row holds between its content and the aligned
    /// token.
    pub(crate) fn buffer(self) -> usize {
        self.buffer
    }

    /// True where the rule measures row widths against a line cap.
    pub(crate) fn has_cap(self) -> bool {
        self.cap.is_some()
    }

    /// Returns a copy of `self` with `release_heads` enabled.
    pub(crate) fn releasing_heads(mut self) -> Self {
        self.release_heads = true;
        self
    }

    /// Returns a copy of `self` carrying `width` as the gap an aligned
    /// row holds ahead of the aligned token.
    pub(crate) fn with_buffer(mut self, width: usize) -> Self {
        self.buffer = width;
        self
    }

    /// Returns a copy of `self` with `strip_singleton` enabled.
    pub(crate) fn with_singleton_strip(mut self) -> Self {
        self.strip_singleton = true;
        self
    }

    /// Returns a copy of `self` carrying `cap` as the governing line
    /// length the run resolves within, each line read at the width
    /// `stranding`'s padding rule and `settling`'s comment rules leave
    /// it at.
    pub(crate) fn within(
        mut self,
        line_length: usize,
        stranding: Stranding,
        settling: Settling,
    ) -> Self {
        self.cap = Some(Cap {
            line_length,
            settling,
            stranding,
        });
        self
    }
}

/// The line limit an aligned run must fit within, with the padding rule
/// and the comment rules whose later edits the cap check counts when it
/// measures each line.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Cap {
    line_length: usize,
    settling: Settling,
    stranding: Stranding,
}
