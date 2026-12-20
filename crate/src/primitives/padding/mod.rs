//! The padding `strip-stranded-padding` drops, read ahead of that rule
//! by a rule measuring a row at the width the pipeline settles it to.
//! [`Stranding`] names the padding rule, whether it runs, and the line
//! length and comment rules its row moves are measured against, so a
//! row its skip directive holds stays out of the prediction and a
//! disabled rule predicts nothing,
//! [`Stranding::edits`] lists every deletion and collapse the rule
//! emits over a source and [`Stranding::groups`] files them as the rule
//! does, [`beside`] merges in the rewrites a later rule forecasts, and
//! [`slack`] sums the columns those edits take off one span.

use std::borrow::Cow;

use itertools::Itertools;
use ruff_diagnostics::Edit;
use ruff_text_size::{Ranged, TextRange};

mod gaps;

use gaps::delimiter_padding_gaps;
pub(crate) use gaps::slack;

use crate::{
    primitives::{
        aligner,
        colon_targets::ColonEmitter,
        comments::Settling,
        edit::singleton_groups,
        inline::display_width,
        range::covers,
        reseat::RowMoves,
        tokens::{is_delimiter_padding, is_interpolated_string_start},
    },
    rules::RuleId,
    source::Source,
};

/// The padding rule a prediction reads, carried by rule slug beside
/// whether the rule runs at all. `line_length` is the budget a row stays
/// within when the rule's edits move it right, the row read at the width
/// the comment rules `settling` names leave it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Stranding {
    enabled: bool,
    line_length: usize,
    rule: RuleId,
    settling: Settling,
}

impl Stranding {
    pub(crate) fn new(rule: RuleId, enabled: bool, line_length: usize, settling: Settling) -> Self {
        Self {
            enabled,
            line_length,
            rule,
            settling,
        }
    }

    /// The delimiter padding runs inside `range` that no skip directive
    /// for the rule holds, which are the runs the rule deletes.
    fn stripped_gaps(self, source: &Source, range: TextRange) -> impl Iterator<Item = TextRange> {
        let scan = has_bracket_near(source, range);
        scan.then(|| {
            delimiter_padding_gaps(source, range)
                .filter(move |gap| !aligner::is_held(source, self.rule, gap.start()))
        })
        .into_iter()
        .flatten()
    }

    /// The fix groups the rule files over the statements and docstrings
    /// `windows` reach, the colon groups and their row moves first and a
    /// group per delimiter padding run inside a window after them, none
    /// where the rule is off.
    fn walk(self, source: &Source, windows: &[TextRange]) -> Vec<Vec<Edit>> {
        if !self.enabled {
            return Vec::new();
        }
        let mut emitter = Emitter {
            groups: Vec::new(),
            moves: RowMoves::default(),
            source,
            stranding: self,
        };
        emitter.walk_within(source, windows);
        let mut groups = emitter.into_groups();
        groups.extend(singleton_groups(
            windows
                .iter()
                .flat_map(|window| self.stripped_gaps(source, *window))
                .map(Edit::range_deletion),
        ));
        groups
    }

    /// Every edit the padding rule emits over `source`, ascending by
    /// start, none where the rule is off. A colon group no shared
    /// column justifies has its pre-colon gap cleared and its post-colon
    /// gap collapsed to one space, each continuation row its value
    /// carries moving with it, and the whitespace run directly inside a
    /// bracket delimiter is deleted, a row the rule's skip directive
    /// holds keeping every gap it carries.
    pub(crate) fn edits(self, source: &Source) -> Vec<Edit> {
        self.edits_within(source, &[source.module_range()])
    }

    /// The edits of [`edits`](Self::edits) that fall inside one of
    /// `windows`, ascending and disjoint, walking only the statements
    /// and docstrings a window reaches. Over the module range this is
    /// every edit, whereas over a splice's windows it is the entries a
    /// reparse there could have changed.
    pub(crate) fn edits_within(self, source: &Source, windows: &[TextRange]) -> Vec<Edit> {
        let mut edits = self.walk(source, windows).concat();
        edits.retain(|edit| covers(edit.range(), windows));
        edits.sort_by_key(Ranged::start);
        edits
    }

    /// The edits of [`edits`](Self::edits) in the fix groups the rule
    /// files, ascending by start, each edit its own group except the
    /// move of a continuation row a stripped value carries, which joins
    /// the group of that value's first `:` edit.
    pub(crate) fn groups(self, source: &Source) -> Vec<Vec<Edit>> {
        let mut groups = self.walk(source, &[source.module_range()]);
        for group in &mut groups {
            group.sort_by_key(Ranged::start);
        }
        groups.sort_by_key(|group| group.first().map(Ranged::start));
        groups
    }

    /// Returns the columns the rule takes off `span`, the display width
    /// of each delimiter padding run it deletes there, or zero where the
    /// rule is off.
    pub(crate) fn stripped_width(self, source: &Source, span: TextRange) -> usize {
        if !self.enabled || !has_bracket_near(source, span) {
            return 0;
        }
        self.stripped_gaps(source, span)
            .map(|gap| display_width(source.slice(gap)))
            .sum()
    }
}

/// True where `range` is non-empty and its bytes, widened one byte left
/// for an opener closing at `range.start()`, carry a bracket character.
fn has_bracket_near(source: &Source, range: TextRange) -> bool {
    if range.is_empty() {
        return false;
    }
    let bytes = source.text().as_bytes();
    let start = range.start().to_usize().saturating_sub(1).min(bytes.len());
    let end = range.end().to_usize().min(bytes.len());
    bytes[start..end]
        .iter()
        .any(|&byte| matches!(byte, b'(' | b')' | b'[' | b']' | b'{' | b'}'))
}

struct Emitter<'a> {
    groups: Vec<Vec<Edit>>,
    /// The continuation rows the stripped values carry, each filed with
    /// the group of the first value's `:` edit.
    moves: RowMoves,
    source: &'a Source,
    stranding: Stranding,
}

impl Emitter<'_> {
    /// Returns `true` where each of `rows` stays within the line length
    /// once it moves `shift` columns beside the moves already recorded
    /// for it, each row read at its [`aligner::settled_row_width`] under
    /// the comment rules and the rule's own delimiter padding deletions
    /// on the row. A move to the left always fits.
    fn fits(&self, rows: &[TextRange], shift: isize) -> bool {
        shift <= 0
            || rows.iter().all(|row| {
                let stripped: Vec<Edit> = self
                    .stranding
                    .stripped_gaps(self.source, self.source.row_tail(row.start()))
                    .map(Edit::range_deletion)
                    .collect();
                aligner::settled_row_width(
                    self.source,
                    row.start(),
                    self.stranding.settling,
                    &stripped,
                )
                .saturating_add_signed(self.moves.shift(row.start()) + shift)
                    <= self.stranding.line_length
            })
    }

    /// The fix groups recorded, each row move appended to the group its
    /// first carrying value's `:` edit opened.
    fn into_groups(mut self) -> Vec<Vec<Edit>> {
        self.moves.file_into(self.source, &mut self.groups);
        self.groups
    }

    /// Opens a fix group holding `edit`, returning its index.
    fn open(&mut self, edit: Edit) -> usize {
        self.groups.push(vec![edit]);
        self.groups.len() - 1
    }
}

impl ColonEmitter for Emitter<'_> {
    /// Clears the pre-colon gap and collapses the post-colon gap to one
    /// space for a group that is not an
    /// [`aligner::is_alignment_candidate`]. A singleton has no neighbor
    /// row, a same-line group has no column distinction, and a
    /// distinct-line group whose rows open at differing baselines shares
    /// no column. A distinct-line group at one baseline belongs to
    /// `align_colons` and emits nothing here. The pre-colon `width > 0`
    /// guard skips a `:` sitting on its own indented line, where the gap
    /// is leading indent rather than padding. The `value_gap` rewrite
    /// skips a value that opens on a later line. The continuation rows
    /// the value carries move with it in the group of its first `:`
    /// edit, unless a row moving right would cross the line length, which
    /// holds every row the value carries where the source wrote it.
    fn handle(&mut self, members: &[aligner::Member]) {
        if aligner::is_alignment_candidate(members) {
            return;
        }
        for &m in members {
            let mut cause = None;
            let pad = if m.width > 0 {
                cause = aligner::space_padding_edit(self.source, m.gap, 0).map(|e| self.open(e));
                0
            } else {
                display_width(self.source.slice(m.gap))
            };
            if let Some(gap) = m.rewritten_value_gap(self.source)
                && let Some(edit) = aligner::space_padding_edit(self.source, gap, 1)
            {
                let group = self.open(edit);
                cause.get_or_insert(group);
            }
            let Some(cause) = cause else {
                continue;
            };
            let shift = m.value_shift(self.source, pad);
            let rows = m.rows_moved_by(self.source, shift);
            if self.fits(&rows, shift) {
                self.moves.carry(cause, &rows, shift);
            }
        }
    }

    fn rule(&self) -> RuleId {
        self.stranding.rule
    }

    fn stranding(&self) -> Stranding {
        self.stranding
    }
}

/// The edits a measure reads a row through once `rewrites` land beside
/// the padding rule, ascending by start with each rewrite ahead of the
/// padding sharing its start. [`slack`] over a range covering a rewrite
/// counts that rewrite and passes over the padding inside it, whereas a
/// range inside the rewrite counts the padding alone. Both lists arrive
/// ascending, and `rewrites` disjoint.
pub(crate) fn beside<'a>(padding: &'a [Edit], rewrites: &[Edit]) -> Cow<'a, [Edit]> {
    if rewrites.is_empty() {
        return Cow::Borrowed(padding);
    }
    Cow::Owned(
        padding
            .iter()
            .merge_by(rewrites, |edit, rewrite| edit.start() < rewrite.start())
            .cloned()
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use rstest::rstest;
    use ruff_text_size::TextSize;

    use super::*;
    use crate::testing::{align_member, parse, range, replacement, stranding};

    fn run_strip(source: &Source, members: &[aligner::Member]) -> Vec<Edit> {
        let mut emitter = Emitter {
            groups: Vec::new(),
            moves: RowMoves::default(),
            source,
            stranding: stranding(true, 88),
        };
        emitter.handle(members);
        emitter.into_groups().concat()
    }

    #[test]
    fn beside_borrows_the_padding_where_no_rewrite_lands() {
        let padding = [Edit::range_deletion(range(1, 2))];
        assert_matches!(beside(&padding, &[]), Cow::Borrowed(_));
    }

    #[test]
    fn beside_orders_a_rewrite_ahead_of_the_padding_sharing_its_start() {
        let padding = [
            Edit::range_deletion(range(1, 2)),
            Edit::range_deletion(range(4, 5)),
            Edit::range_deletion(range(10, 11)),
        ];
        let rewrites = [replacement("f", 4, 10)];
        let ranges: Vec<_> = beside(&padding, &rewrites)
            .iter()
            .map(Ranged::range)
            .collect();
        assert_eq!(
            ranges,
            [range(1, 2), range(4, 10), range(4, 5), range(10, 11)]
        );
    }

    #[rstest]
    #[case::covering_the_rewrite(0, 16, 6)]
    #[case::inside_the_rewrite(11, 16, 2)]
    fn slack_counts_a_rewrite_or_the_padding_inside_it_but_never_both(
        #[case] start: u32,
        #[case] end: u32,
        #[case] expected: isize,
    ) {
        let source = parse("x = \"%s\" % ( a )\n");
        let padding = [
            Edit::range_deletion(range(12, 13)),
            Edit::range_deletion(range(14, 15)),
        ];
        let rewrites = [replacement("f\"{a}\"", 4, 16)];
        assert_eq!(
            slack(&source, &beside(&padding, &rewrites), range(start, end)),
            expected
        );
    }

    #[rstest]
    #[case::held_row(
        "x = call( 1 )  # prose: skip[strip-stranded-padding]\ny = [ 2 ]\n",
        true,
        &["[ 2", "2 ]"]
    )]
    #[case::rule_off("x = call( 1 )\n", false, &[])]
    fn edits_skip_a_held_row_and_a_rule_that_is_off(
        #[case] src: &str,
        #[case] enabled: bool,
        #[case] padded: &[&str],
    ) {
        let source = parse(src);
        let stranding = stranding(enabled, 88);
        let gaps: Vec<u32> = stranding
            .edits(&source)
            .iter()
            .map(|edit| edit.start().to_u32())
            .collect();
        let expected: Vec<u32> = padded
            .iter()
            .map(|pair| {
                let at = src.find(pair).expect("the pair is in the source");
                u32::try_from(at + pair.find(' ').expect("a padded pair")).expect("fits")
            })
            .collect();
        assert_eq!(gaps, expected);
    }

    #[rstest]
    #[case::within_the_line_length(14, 2)]
    #[case::past_the_line_length(13, 1)]
    fn edits_move_a_row_right_only_within_the_line_length(
        #[case] line_length: usize,
        #[case] expected: usize,
    ) {
        // The `:` gains its space and moves `(1,` one column right, which
        // carries the 13-column row beneath it to 14.
        let source = parse("x = {\"k\":(1,\n          2)}\n");
        let stranding = stranding(true, line_length);
        assert_eq!(stranding.edits(&source).len(), expected);
    }

    #[test]
    fn groups_file_a_row_move_with_the_colon_edit_moving_it() {
        let source = parse("x = {\"k\"  : (1,\n             2)}\ny = [ 3]\n");
        let groups: Vec<Vec<TextRange>> = stranding(true, 88)
            .groups(&source)
            .iter()
            .map(|group| group.iter().map(Ranged::range).collect())
            .collect();
        assert_eq!(
            groups,
            [vec![range(8, 10), range(16, 18)], vec![range(38, 39)]]
        );
    }

    #[test]
    fn strip_handles_empty_members_slice() {
        assert!(run_strip(&parse(""), &[]).is_empty());
    }

    #[test]
    fn strip_leaves_a_value_gap_that_crosses_a_line_break() {
        // A colon whose value opens on a later line keeps its placement,
        // so the pre-colon padding strips whereas the post-colon gap is
        // not collapsed across the break.
        let source = parse("d = {\"k\"  :\n    v}\n");
        let member =
            align_member(range(8, 10), 0, 3).with_value_gap(TextSize::of(':'), TextSize::new(16));
        let edits = run_strip(&source, &[member]);
        assert_eq!(edits.len(), 1);
        assert_eq!(edits[0].range(), range(8, 10));
    }

    #[test]
    fn strip_skips_multi_member_groups_on_distinct_lines() {
        // Both rows open at a column-0 baseline, so the distinct-line
        // group stays a candidate and passes through to `align_colons`.
        let source = parse("ab: 1\ncd: 2\n");
        let members = [
            align_member(range(2, 2), 0, 2),
            align_member(range(8, 8), 6, 2),
        ];
        assert!(run_strip(&source, &members).is_empty());
    }

    #[test]
    fn strip_skips_zero_width_member_with_empty_gap() {
        assert!(run_strip(&parse(""), &[align_member(range(0, 0), 0, 0)]).is_empty());
    }

    #[test]
    fn strip_skips_zero_width_member_with_indent_gap() {
        assert!(run_strip(&parse("x: 1\n"), &[align_member(range(0, 4), 0, 0)]).is_empty());
    }

    #[test]
    fn strip_strips_every_member_when_colons_share_a_line() {
        let source = parse("{x: 1, y: 2}\n");
        let members = [
            align_member(range(3, 5), 0, 3),
            align_member(range(8, 10), 0, 5),
        ];
        assert_eq!(run_strip(&source, &members).len(), 2);
    }

    #[test]
    fn strip_strips_multi_member_groups_at_differing_baselines() {
        // Distinct lines opening at different indents (free inside the
        // brackets), so the `:`s share no column and the pre-`:` padding
        // strips the way a singleton's does.
        let source = parse("d = {\n    \"ab\"  : 1,\n        \"cd\"  : 2,\n}\n");
        let members = [
            align_member(range(14, 16), 6, 4),
            align_member(range(33, 35), 21, 4),
        ];
        assert_eq!(run_strip(&source, &members).len(), 2);
    }

    #[test]
    fn strip_strips_singleton_with_content_and_gap() {
        let edits = run_strip(&parse("abc  : 1\n"), &[align_member(range(3, 5), 0, 3)]);
        assert_eq!(edits.len(), 1);
        assert_eq!(edits[0].start(), TextSize::new(3));
        assert_eq!(edits[0].end(), TextSize::new(5));
    }

    #[test]
    fn stripped_width_handles_empty_bracket_free_and_adjacent_opener_spans() {
        let source = parse("x = ( a ) + b\n");
        let s = stranding(true, 88);
        assert_eq!(s.stripped_width(&source, range(0, 0)), 0);
        assert_eq!(s.stripped_width(&source, range(12, 13)), 0);
        // Range starting immediately after `(` still sees the space after `(`.
        assert_eq!(s.stripped_width(&source, range(5, 7)), 1);
    }
}
