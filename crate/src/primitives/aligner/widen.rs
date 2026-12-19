//! Predicts the widening the rule's own later groups seat on each
//! line, read by a column decided earlier in the pass.

use ruff_text_size::{TextRange, TextSize};

use super::{Member, Settings};
use crate::source::Source;

/// One member's line start, its gap, and the widening it seats on
/// that line.
pub(crate) type Widening = (TextSize, TextRange, isize);

/// The widening each collected member seats on its own line, the gap
/// ahead of the token brought to the settings' buffer and the
/// post-operator gap brought to one space, beside the move of each
/// continuation row a decided column carries, keyed by an empty gap at
/// the row's start. A line-cap check adds the entries of the other
/// members sharing a member's line, and an entry goes below zero where
/// the rule narrows a gap.
#[derive(Default)]
pub(crate) struct Widenings(Vec<Widening>);

impl Widenings {
    /// `entries`, each a member's line, gap, and widening, ordered by
    /// line and gap.
    pub(crate) fn from_entries(mut entries: Vec<Widening>) -> Self {
        entries.sort_unstable_by_key(|&(line, gap, _)| (line, gap.start()));
        Self(entries)
    }

    /// Builds the widening entries for `members` under `settings`,
    /// dropping zero entries.
    pub(crate) fn of(
        source: &Source,
        settings: Settings,
        members: impl Iterator<Item = Member>,
    ) -> Self {
        Self::from_entries(widening_entries(source, settings, members))
    }

    /// The widening the other collected members seat on `member`'s
    /// line, zero where none share it.
    pub(crate) fn delta(&self, member: Member) -> isize {
        self.line(member.line_start)
            .filter(|&&(_, gap, _)| gap != member.gap)
            .map(|&(.., delta)| delta)
            .sum()
    }

    /// Merges `other`'s entries into this table, keeping it ordered by
    /// line and gap.
    pub(crate) fn merge(&mut self, other: Self) {
        if other.0.is_empty() {
            return;
        }
        self.0.extend(other.0);
        self.0
            .sort_unstable_by_key(|&(line, gap, _)| (line, gap.start()));
    }

    /// The widening every collected member seats on the line opening at
    /// `line_start`, zero where none sits there.
    pub(crate) fn on_line(&self, line_start: TextSize) -> isize {
        self.line(line_start).map(|&(.., delta)| delta).sum()
    }

    /// Seats the `delta` columns a decided column moves the continuation
    /// row opening at `line_start` by, read by every later line-cap check
    /// over that row.
    pub(crate) fn seat_row(&mut self, line_start: TextSize, delta: isize) {
        let entry = (line_start, TextRange::empty(line_start), delta);
        let slot = self
            .0
            .partition_point(|&(line, gap, _)| (line, gap.start()) <= (line_start, line_start));
        self.0.insert(slot, entry);
    }

    /// The entries on the line opening at `line_start`.
    fn line(&self, line_start: TextSize) -> impl Iterator<Item = &Widening> {
        let from = self.0.partition_point(|&(line, ..)| line < line_start);
        self.0[from..]
            .iter()
            .take_while(move |&&(line, ..)| line == line_start)
    }
}

/// The widening entry each of `members` seats on its own line under
/// `settings`, the gap ahead of the token brought to the settings'
/// buffer and the post-operator gap brought to one space, zero entries
/// dropped.
pub(crate) fn widening_entries(
    source: &Source,
    settings: Settings,
    members: impl Iterator<Item = Member>,
) -> Vec<Widening> {
    members
        .filter_map(|m| {
            let delta = m.value_shift(source, settings.buffer);
            (delta != 0).then_some((m.line_start, m.gap, delta))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        config::MaxShift,
        testing::{align_member, parse, range},
    };

    fn settings() -> Settings {
        Settings::aligned(MaxShift::default())
    }

    #[test]
    fn delta_answers_zero_for_a_member_alone_on_its_line() {
        let source = parse("a=1\nbc=2\n");
        let members = [
            align_member(range(1, 1), 0, 1),
            align_member(range(6, 6), 4, 2),
        ];
        let widenings = Widenings::of(&source, settings(), members.iter().copied());
        assert_eq!(widenings.delta(members[0]), 0);
    }

    #[test]
    fn delta_sums_only_the_other_members_sharing_the_line() {
        let source = parse("f(a=1, b=2)\n");
        let members = [
            align_member(range(3, 3), 0, 1),
            align_member(range(8, 8), 0, 1),
        ];
        let widenings = Widenings::of(&source, settings(), members.iter().copied());
        assert_eq!(widenings.delta(members[0]), 1);
    }

    #[test]
    fn of_drops_a_member_already_at_the_buffer() {
        let source = parse("a =1\n");
        let members = [align_member(range(1, 2), 0, 1)];
        let widenings = Widenings::of(&source, settings(), members.iter().copied());
        assert!(widenings.0.is_empty());
    }

    #[test]
    fn of_keeps_a_negative_entry_where_the_gap_narrows() {
        let source = parse("a   =1\n");
        let members = [align_member(range(1, 4), 0, 1)];
        let widenings = Widenings::of(&source, settings(), members.iter().copied());
        assert_eq!(widenings.0, vec![(TextSize::new(0), range(1, 4), -2)]);
    }

    #[test]
    fn on_line_sums_every_member_on_the_line() {
        let source = parse("f(a=1, b=2)\n");
        let members = [
            align_member(range(3, 3), 0, 1),
            align_member(range(8, 8), 0, 1),
        ];
        let widenings = Widenings::of(&source, settings(), members.iter().copied());
        assert_eq!(widenings.on_line(TextSize::new(0)), 2);
    }

    #[test]
    fn merge_combines_widenings_in_line_and_gap_order() {
        let mut base = Widenings::from_entries(vec![(TextSize::new(10), range(12, 12), 2)]);
        base.merge(Widenings::default());
        assert_eq!(base.on_line(TextSize::new(10)), 2);

        base.merge(Widenings::from_entries(vec![
            (TextSize::new(0), range(3, 3), 1),
            (TextSize::new(10), range(10, 10), -1),
        ]));
        assert_eq!(base.on_line(TextSize::new(0)), 1);
        assert_eq!(base.on_line(TextSize::new(10)), 1);
    }
}
