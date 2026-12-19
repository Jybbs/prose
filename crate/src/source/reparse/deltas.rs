//! The old-to-new offset slide a rule's applied edits describe.

use std::cell::Cell;

use itertools::Itertools;
use ruff_diagnostics::{SourceMap, SourceMarker};
use ruff_text_size::{TextRange, TextSize};

/// The old-to-new offset slide a rule's applied edits describe, read off
/// the `SourceMap` the weave of those edits produced.
///
/// Each lookup opens on the marker count the last lookup of its kind
/// ended at, which the token merge's ascending reads keep current, and
/// searches the whole map only where the offset lies outside that count
/// and the next, as where the tree slide steps from a node's end back to
/// a child opening before a marker that end passed.
pub(super) struct Deltas<'map> {
    /// The count of markers strictly before the last offset
    /// [`shift_before`](Self::shift_before) read.
    before: Cell<usize>,
    markers: &'map [SourceMarker],
    /// The count of markers at or before the last offset
    /// [`shift`](Self::shift) read.
    past: Cell<usize>,
}

impl<'map> Deltas<'map> {
    pub(super) fn new(map: &'map SourceMap) -> Self {
        Self {
            before: Cell::new(0),
            markers: map.markers(),
            past: Cell::new(0),
        }
    }

    /// The count of leading markers `ahead` admits, read at the count
    /// `hint` holds or one past it before any search, and stored back.
    fn leading(&self, hint: &Cell<usize>, ahead: impl Fn(&SourceMarker) -> bool) -> usize {
        let markers = self.markers;
        let holds = |count: usize| {
            (count == 0 || ahead(&markers[count - 1]))
                && markers.get(count).is_none_or(|marker| !ahead(marker))
        };
        let last = hint.get();
        let count = if holds(last) {
            last
        } else if last < markers.len() && holds(last + 1) {
            last + 1
        } else {
            markers.partition_point(ahead)
        };
        hint.set(count);
        count
    }

    /// `offset` moved by the last of the first `count` markers, left
    /// where it is when `count` is zero.
    fn moved(&self, offset: TextSize, count: usize) -> TextSize {
        self.markers[..count]
            .last()
            .map_or(offset, |marker| marker.dest() + (offset - marker.source()))
    }

    /// One span per marker pair, both endpoints read through `side`,
    /// which picks the buffer the spans are measured against.
    fn spans<F: Fn(&SourceMarker) -> TextSize>(
        &self,
        side: F,
    ) -> impl Iterator<Item = TextRange> + use<'_, 'map, F> {
        self.markers
            .iter()
            .tuples()
            .map(move |(start, end)| TextRange::new(side(start), side(end)))
    }

    /// The source offset of the first edit, `None` when the map carries
    /// no edits.
    pub(super) fn first_source(&self) -> Option<TextSize> {
        self.markers.first().map(SourceMarker::source)
    }

    /// True where nothing in `range` moves, the span closing before the
    /// first edit or the map carrying no edit at all.
    pub(super) fn holds_still(&self, range: TextRange) -> bool {
        self.markers
            .first()
            .is_none_or(|first| range.end() < first.source())
    }

    /// The spans the edits replaced, ascending, in the buffer they were
    /// measured against, one per marker pair.
    pub(super) fn replaced(&self) -> impl Iterator<Item = TextRange> + use<'_, 'map> {
        self.spans(SourceMarker::source)
    }

    /// Returns the last marker at or before `offset` and the next
    /// marker's source, every offset between the two moving by that
    /// marker's delta, each `None` where no such marker exists.
    pub(super) fn run(&self, offset: TextSize) -> (Option<&'map SourceMarker>, Option<TextSize>) {
        let count = self.leading(&self.past, |marker| marker.source() <= offset);
        let markers = self.markers;
        (
            markers[..count].last(),
            markers.get(count).map(SourceMarker::source),
        )
    }

    /// `offset` moved by the delta of the last marker at or before it,
    /// left where it is when no marker precedes it.
    pub(super) fn shift(&self, offset: TextSize) -> TextSize {
        let count = self.leading(&self.past, |marker| marker.source() <= offset);
        self.moved(offset, count)
    }

    /// `offset` moved by the delta of the last marker strictly before
    /// it, so an edit opening at `offset` lands past it.
    pub(super) fn shift_before(&self, offset: TextSize) -> TextSize {
        let count = self.leading(&self.before, |marker| marker.source() < offset);
        self.moved(offset, count)
    }

    /// `range` moved to where the woven text holds it.
    pub(super) fn slide(&self, range: TextRange) -> TextRange {
        TextRange::new(self.shift(range.start()), self.shift(range.end()))
    }

    /// A statement's own span moved to where the woven text holds it,
    /// an insertion at its start landing ahead of it. `None` where an
    /// edit swallowed the statement's opening.
    pub(super) fn slide_stmt(&self, range: TextRange) -> Option<TextRange> {
        let (start, end) = (self.shift(range.start()), self.shift(range.end()));
        (start <= end).then(|| TextRange::new(start, end))
    }

    /// A token over `range` the reparse leaves standing, moved to where
    /// the woven text holds it, an insertion at a token's end landing
    /// past it and a zero-width token sitting past text inserted where
    /// it stands.
    pub(super) fn slide_token(&self, range: TextRange) -> TextRange {
        if range.is_empty() {
            self.slide(range)
        } else {
            TextRange::new(self.shift(range.start()), self.shift_before(range.end()))
        }
    }

    /// A span over `held` moved to where the woven text holds it, an
    /// insertion at its start landing inside it, and a span the edits
    /// swallowed whole closing empty at its end.
    pub(super) fn slide_window(&self, held: TextRange) -> TextRange {
        let end = self.shift(held.end());
        TextRange::new(self.shift_before(held.start()).min(end), end)
    }

    /// The spans the edits wrote, ascending, in the woven text.
    pub(super) fn written(&self) -> impl Iterator<Item = TextRange> + use<'_, 'map> {
        self.spans(SourceMarker::dest)
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;
    use ruff_diagnostics::Edit;

    use super::*;
    use crate::testing::{range, replacement, woven};

    /// The map `edits` produce over `text`, the pairing [`Deltas`] reads.
    fn mapped(text: &str, edits: Vec<Edit>) -> SourceMap {
        woven(text, edits).1
    }

    #[rstest]
    #[case::a_span_closing_before_the_edit(range(0, 2), true)]
    #[case::a_span_closing_where_the_edit_opens(range(0, 3), false)]
    #[case::a_span_reaching_past_the_edit(range(0, 4), false)]
    #[case::a_span_opening_after_the_edit(range(5, 6), false)]
    fn holds_still_reads_whether_a_span_closes_ahead_of_the_first_edit(
        #[case] span: TextRange,
        #[case] expected: bool,
    ) {
        let map = mapped("abcdef", vec![replacement("X", 3, 4)]);

        assert_eq!(Deltas::new(&map).holds_still(span), expected);
    }

    #[test]
    fn replaced_and_written_pair_each_edit_with_its_woven_span() {
        let map = mapped("abcdef", vec![replacement("XX", 1, 2)]);
        let deltas = Deltas::new(&map);

        assert_eq!(deltas.replaced().collect::<Vec<_>>(), [range(1, 2)]);
        assert_eq!(deltas.written().collect::<Vec<_>>(), [range(1, 3)]);
    }

    #[rstest]
    #[case::ahead_of_every_edit(vec![replacement("XX", 3, 4)], range(0, 2), range(0, 2))]
    #[case::past_a_narrowing_edit(vec![Edit::range_deletion(range(1, 3))], range(4, 6), range(2, 4))]
    #[case::past_a_widening_edit(vec![replacement("XX", 1, 2)], range(3, 5), range(4, 6))]
    #[case::past_two_insertions(
        vec![
            Edit::insertion("X".to_owned(), 1u32.into()),
            Edit::insertion("Y".to_owned(), 3u32.into()),
        ],
        range(4, 6),
        range(6, 8)
    )]
    #[case::a_zero_width_range(vec![replacement("XX", 1, 2)], range(4, 4), range(5, 5))]
    fn slide_moves_a_range_by_the_deltas_ahead_of_it(
        #[case] edits: Vec<Edit>,
        #[case] span: TextRange,
        #[case] expected: TextRange,
    ) {
        let map = mapped("abcdef", edits);

        assert_eq!(Deltas::new(&map).slide(span), expected);
    }

    #[rstest]
    #[case::ahead_of_the_edit(range(0, 3), Some(range(0, 3)))]
    #[case::past_the_edit(range(9, 12), Some(range(3, 6)))]
    #[case::opening_inside_the_edit(range(5, 9), None)]
    fn slide_stmt_declines_a_statement_whose_opening_an_edit_swallowed(
        #[case] stmt: TextRange,
        #[case] expected: Option<TextRange>,
    ) {
        let map = mapped("abcdefghijkl", vec![Edit::range_deletion(range(3, 9))]);

        assert_eq!(Deltas::new(&map).slide_stmt(stmt), expected);
    }

    #[rstest]
    #[case::no_edit(vec![])]
    #[case::one_edit(vec![replacement("XX", 3, 4)])]
    #[case::a_deletion_and_an_insertion(vec![
        Edit::range_deletion(range(2, 4)),
        Edit::insertion("Y".to_owned(), 8u32.into()),
    ])]
    #[case::adjacent_edits(vec![
        replacement("X", 1, 2),
        replacement("YY", 2, 3),
        replacement("Z", 7, 9),
    ])]
    fn lookups_out_of_order_and_past_the_last_marker_match_the_full_search(
        #[case] edits: Vec<Edit>,
    ) {
        let map = mapped("abcdefghijklmn", edits);
        let markers = map.markers();
        let full = |offset: TextSize, ahead: fn(&SourceMarker, TextSize) -> bool| {
            let count = markers.partition_point(|marker| ahead(marker, offset));
            markers[..count]
                .last()
                .map_or(offset, |marker| marker.dest() + (offset - marker.source()))
        };
        let ascending: Vec<u32> = (0..=14).chain([40, 100]).collect();
        let descending: Vec<u32> = ascending.iter().rev().copied().collect();
        let shuffled = vec![
            9, 2, 100, 0, 6, 6, 13, 1, 40, 11, 3, 14, 5, 0, 12, 7, 4, 10, 8,
        ];

        for order in [ascending, descending, shuffled] {
            let deltas = Deltas::new(&map);
            for offset in order.into_iter().map(TextSize::from) {
                assert_eq!(
                    deltas.shift(offset),
                    full(offset, |marker, offset| marker.source() <= offset)
                );
                assert_eq!(
                    deltas.shift_before(offset),
                    full(offset, |marker, offset| marker.source() < offset)
                );
            }
        }
    }
}
