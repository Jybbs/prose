//! Own-line comment-block detection between two statements: the
//! leading block, whether it reads as a banner or heading, and where
//! the block binding to the member below it starts. A run anchors in
//! place on a section marker, a suppression directive, or a tool
//! pragma, and binds to the member otherwise, whatever blank line sits
//! between the two. The trailing-comment gap the banding and spacing
//! rules seat lives here too, with the width a comment takes behind
//! it, the [`Settling`] a measuring rule reads a trailing comment's
//! settled width from, and the `# prose: keep` marker trailing a
//! dict's or a dunder list's bracket line or a class header.

use ruff_python_trivia::{CommentRanges, PythonWhitespace};
use ruff_source_file::{LineRanges, UniversalNewlines};
use ruff_text_size::{Ranged, TextLen, TextRange, TextSize};

use crate::{
    primitives::{
        aligner::is_held, blanks::whitespace_start_before, inline::display_width, orderer::body_end,
    },
    rules::RuleId,
    source::Source,
    suppression::{is_directive_comment, is_pragma_comment},
};

mod banners;
mod keep;
mod noqa;

pub(crate) use banners::is_banner_block;
pub(crate) use keep::{class_keeps_order, has_keep_marker};
pub(crate) use noqa::{noqa_marker, noqa_names};

/// The characters whose appearance directly after a comment's hash run
/// leaves the opener untouched, covering the shebang, the quoted and
/// piped forms, and the structured `#:` attribute-doc marker.
const EXEMPT_LEADERS: [char; 4] = ['!', '\'', ':', '|'];

/// The gap PEP 8 seats between code and a trailing comment.
pub(crate) const TRAILING_GAP: &str = "  ";

/// The two comment rules a measuring rule predicts over a trailing
/// comment, the one seating the gap ahead of it and the one settling
/// the opener between its hash run and its text, which also widens
/// that gap to the [`TRAILING_GAP`] floor, each carried by slug and
/// `None` where the rule is off.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct Settling {
    pub(crate) gap: Option<RuleId>,
    pub(crate) opener: Option<RuleId>,
}

impl Settling {
    /// The columns the trailing `comment` carries away from the width
    /// the comment rules settle it to, negative where they widen the
    /// line. The gap ahead of the comment measures against the
    /// [`TRAILING_GAP`] where the gap rule runs on the line and `gap`
    /// is not a span the caller rewrites itself, against that floor
    /// alone where only the opener rule runs, and the opener measures
    /// against the one space the opener rule leaves where that rule
    /// runs on the line.
    pub(crate) fn slack(
        self,
        source: &Source,
        comment: TextRange,
        gap: TextRange,
        own: TextRange,
    ) -> isize {
        let settles =
            |rule: Option<RuleId>| rule.is_some_and(|rule| !is_held(source, rule, comment.start()));
        let width = |span: TextRange| display_width(source.slice(span)).cast_signed();
        let floored = width(gap) - TRAILING_GAP.len().cast_signed();
        let gap_slack = if gap == own {
            0
        } else if settles(self.gap) {
            floored
        } else if settles(self.opener) {
            floored.min(0)
        } else {
            0
        };
        let opener_slack = if settles(self.opener) {
            settled_opener(source, comment, false)
                .map_or(0, |(opener, settled)| width(opener) - settled.cast_signed())
        } else {
            0
        };
        gap_slack + opener_slack
    }
}

/// True when `block` holds its position rather than binding to the
/// member below it, carrying a section marker, a suppression directive,
/// or a tool pragma on any of its lines.
pub(crate) fn anchors_in_place(source: &Source, block: TextRange) -> bool {
    is_banner_block(source, block)
        || source.slice(block).universal_newlines().any(|line| {
            let line = line.as_str().trim_start();
            is_directive_comment(line) || is_pragma_comment(line)
        })
}

/// The start of the block binding to the member at `item_start`, the
/// own-line comment run in `[lower, item_start)` when that run binds,
/// or `item_start`'s line start when the run anchors in place, opens at
/// another indent, or no comment sits there. A blank line above the
/// member leaves the run bound, and a `lower` past the line start
/// returns `item_start` itself.
pub(super) fn bound_block_start(
    source: &Source,
    lower: TextSize,
    item_start: TextSize,
) -> TextSize {
    let line_start = source.text().line_start(item_start);
    if lower > line_start {
        return item_start;
    }
    leading_comment_block(source, lower, item_start)
        .filter(|block| {
            !anchors_in_place(source, *block)
                && source.line_indent_width(block.start()) == source.line_indent_width(item_start)
        })
        .map_or(line_start, TextRange::start)
}

/// Returns the end of the comments closing the body of the statement
/// opening at `stmt_start`. The scan starts at `line_end`, the end of the
/// statement's last line, and runs up to `upper` across blank lines,
/// taking each own-line comment indented deeper than the statement. It
/// stops at a comment at the statement's indent or shallower, at code, and
/// at a notebook cell wall, and returns `None` where no comment closes the
/// body.
pub(crate) fn closing_comments_end(
    source: &Source,
    stmt_start: TextSize,
    line_end: TextSize,
    upper: TextSize,
) -> Option<TextSize> {
    let comments = source
        .comment_ranges()
        .comments_in_range(TextRange::new(line_end, upper.max(line_end)));
    if comments.is_empty() {
        return None;
    }
    let text = source.text();
    let indent = source.line_indent_width(stmt_start);
    let mut end = None;
    for comment in comments {
        if !text[TextRange::new(end.unwrap_or(line_end), comment.start())]
            .trim()
            .is_empty()
            || !CommentRanges::is_own_line(comment.start(), text)
            || source.line_indent_width(comment.start()) <= indent
            || !source.same_cell(stmt_start, comment.start())
        {
            break;
        }
        end = Some(comment.end());
    }
    end
}

/// True when an own-line comment block leads `items[i]`, reached across
/// the blank run between the two and stopped at a notebook cell wall.
/// A comment closing the body of the item above, which travels with
/// that item through a reorder, leads nothing.
pub(super) fn comment_leads(source: &Source, items: &[impl Ranged], i: usize) -> bool {
    let text = source.text();
    let item_start = items[i].start();
    let line_start = text.line_start(item_start);
    let above = whitespace_start_before(source, line_start);
    let closed = i
        .checked_sub(1)
        .map_or(TextSize::default(), |prev| body_end(source, items, prev));
    leading_comment_block(source, text.line_start(above).max(closed), line_start).is_some()
}

/// True where every comment inside `gap` sits inside the block of one
/// of `slots`, the members a fold leaves standing between a pair it
/// joins.
pub(crate) fn comments_held_by(
    source: &Source,
    gap: TextRange,
    blocks: &[TextRange],
    slots: impl Iterator<Item = usize> + Clone,
) -> bool {
    source
        .comment_ranges()
        .comments_in_range(gap)
        .iter()
        .all(|comment| {
            slots
                .clone()
                .any(|slot| blocks[slot].contains_range(*comment))
        })
}

/// True when `marks` accepts the text of the trailing comment on the
/// row holding `span`'s start or on the row holding its end.
pub(super) fn end_rows_carry(
    source: &Source,
    span: impl Ranged,
    marks: impl Fn(&str) -> bool,
) -> bool {
    [span.start(), span.end()]
        .into_iter()
        .filter_map(|offset| trailing_comment(source, offset))
        .any(|comment| marks(source.slice(comment)))
}

/// Returns the range spanning every own-line comment between `lower`
/// and `upper`, from the first comment's line start to the last
/// comment's end, so a blank run dividing two comment runs falls
/// inside it. `None` when no own-line comment sits in that gap.
/// End-of-line comments on the predecessor's line are excluded.
pub(crate) fn leading_comment_block(
    source: &Source,
    lower: TextSize,
    upper: TextSize,
) -> Option<TextRange> {
    let text = source.text();
    let mut own_lines = source
        .comment_ranges()
        .comments_in_range(TextRange::new(lower, upper))
        .iter()
        .copied()
        .filter(|r| CommentRanges::is_own_line(r.start(), text));
    let first = own_lines.next()?;
    let last = own_lines.next_back().unwrap_or(first);
    Some(TextRange::new(text.line_start(first.start()), last.end()))
}

/// The whitespace run between the hash run of the comment at `range`
/// and its text, paired with the width that run settles to, which is
/// one space ahead of text and none where no text follows. `None` where
/// the opener passes through, covering an exempt leader and a
/// `columnar` comment whose run already opens on a space.
pub(crate) fn settled_opener(
    source: &Source,
    range: TextRange,
    columnar: bool,
) -> Option<(TextRange, usize)> {
    let body = source.slice(range).trim_start_matches('#');
    if body.starts_with(EXEMPT_LEADERS) {
        return None;
    }
    let text = body.trim_whitespace_start();
    if columnar && body.starts_with(' ') && !text.is_empty() {
        return None;
    }
    let opener = TextRange::at(
        range.end() - body.text_len(),
        body.text_len() - text.text_len(),
    );
    Some((opener, usize::from(!text.is_empty())))
}

/// The trailing comment on `offset`'s line, `None` where that line
/// carries no comment or carries an own-line one alone.
pub(crate) fn trailing_comment(source: &Source, offset: TextSize) -> Option<TextRange> {
    let line = source.text().full_line_range(offset);
    source
        .comment_ranges()
        .comments_in_range(line)
        .iter()
        .find(|comment| !CommentRanges::is_own_line(comment.start(), source.text()))
        .copied()
}

/// The columns `comment` occupies as a trailing comment, its own indent
/// dropped and the trailing gap counted ahead of it.
pub(crate) fn trailing_width(source: &Source, comment: TextRange) -> usize {
    TRAILING_GAP.len() + display_width(source.slice(comment).trim_start())
}

/// The comment block between the first two statements of `s`, the gap
/// every block test reads.
#[cfg(test)]
fn gap_block(s: &Source) -> Option<TextRange> {
    let body = &s.ast().body;
    leading_comment_block(s, body[0].end(), body[1].start())
}

#[cfg(test)]
mod tests {
    use rstest::rstest;
    use unicode_width::UnicodeWidthStr;

    use super::*;
    use crate::testing::{notebook, parse, range};

    /// Both comment rules on, carried by slug.
    fn settling() -> Settling {
        Settling {
            gap: Some(RuleId::from("align-comments")),
            opener: Some(RuleId::from("normalize-comment-spacing")),
        }
    }

    #[rstest]
    #[case("x = 1\n# describes a\ndef a(): pass\n", false)]
    #[case("x = 1\n# --- Section ---\ndef a(): pass\n", true)]
    #[case("x = 1\n# prose: off\ndef a(): pass\n", true)]
    #[case("x = 1\n### Heading\ndef a(): pass\n", true)]
    #[case("x = 1\n# noqa: E501\ndef a(): pass\n", true)]
    #[case("if x:\n    pass\n    # type: ignore\ndef a(): pass\n", true)]
    fn anchors_in_place_spots_a_marker_a_directive_or_a_pragma(
        #[case] src: &str,
        #[case] expected: bool,
    ) {
        let s = parse(src);
        let block = gap_block(&s).expect("block");
        assert_eq!(anchors_in_place(&s, block), expected);
    }

    #[rstest]
    #[case("x = 1\n# describes a\ndef a(): pass\n", "# describes a")]
    #[case("x = 1\n# describes a\n\ndef a(): pass\n", "# describes a")]
    #[case("x = 1\n# one\n# two\n\ndef a(): pass\n", "# one\n# two")]
    #[case("x = 1\n# --- Section ---\ndef a(): pass\n", "")]
    #[case("x = 1\n# --- Section ---\n# describes a\ndef a(): pass\n", "")]
    #[case("x = 1\n# fmt: on\n\ndef a(): pass\n", "")]
    #[case("x = 1\n# type: ignore\n\ndef a(): pass\n", "")]
    #[case("if x:\n    pass\n    # describes a\ndef a(): pass\n", "")]
    #[case("x = 1\n\ndef a(): pass\n", "")]
    fn bound_block_start_binds_a_run_that_holds_no_anchor(#[case] src: &str, #[case] bound: &str) {
        let s = parse(src);
        let body = &s.ast().body;
        let item_start = body[1].start();
        let start = bound_block_start(&s, body[0].end(), item_start);
        assert_eq!(
            s.slice(TextRange::new(start, s.text().line_start(item_start)))
                .trim_end(),
            bound,
        );
    }

    #[test]
    fn bound_block_start_holds_at_a_member_sharing_its_line() {
        let s = parse("x = 1; y = 2\n");
        let body = &s.ast().body;
        let item_start = body[1].start();
        assert_eq!(
            bound_block_start(&s, body[0].end(), item_start),
            item_start,
            "a second statement on one line reaches back over nothing",
        );
    }

    #[rstest]
    #[case("# describes it\nimport os\n", true)]
    #[case("# describes it\n\nimport os\n", true)]
    #[case("# one\n# two\n\n\nimport os\n", true)]
    #[case("import os\n", false)]
    #[case("x = 1\n\nimport os\n", false)]
    #[case("x = 1  # trail\n\nimport os\n", false)]
    #[case("# far above\nx = 1\n\nimport os\n", false)]
    #[case::closing_the_item_above("x = 1  # trail\n       # runs on\nimport os\n", false)]
    #[case::closing_across_a_blank_run("x = 1  # trail\n       # runs on\n\nimport os\n", false)]
    #[case::leading_below_a_closing_run(
        "x = 1  # trail\n       # runs on\n# describes it\nimport os\n",
        true
    )]
    #[case::deeper_line_inside_a_leading_block(
        "x = 1\n# describes it\n    # and more\nimport os\n",
        true
    )]
    fn comment_leads_reaches_a_block_across_the_blank_run(
        #[case] src: &str,
        #[case] expected: bool,
    ) {
        let s = parse(src);
        let body = &s.ast().body;
        assert_eq!(comment_leads(&s, body, body.len() - 1), expected);
    }

    #[rstest]
    #[case::across_a_blank_run(&["# describes it\n", "import os"])]
    #[case::written_tight(&["# describes it", "import os"])]
    fn comment_leads_stops_at_a_notebook_cell_wall(#[case] cells: &[&str]) {
        let s = notebook(cells);
        let body = &s.ast().body;
        assert!(!comment_leads(&s, body, body.len() - 1));
    }

    #[rstest]
    #[case::no_comment_in_the_gap(range(0, 5), 0..0, true)]
    #[case::a_standing_block_holds_it(range(5, 19), 1..2, true)]
    #[case::no_standing_block_holds_it(range(5, 19), 0..1, false)]
    #[case::no_standing_block_at_all(range(5, 19), 0..0, false)]
    fn comments_held_by_reads_whether_a_standing_block_covers_each_comment(
        #[case] gap: TextRange,
        #[case] slots: std::ops::Range<usize>,
        #[case] expected: bool,
    ) {
        let source = parse("x = 1\n# lead\ny = 2\n");
        let blocks = [range(0, 5), range(6, 19)];

        assert_eq!(comments_held_by(&source, gap, &blocks, slots), expected);
    }

    #[test]
    fn leading_comment_block_returns_block_for_chain_of_own_line_comments() {
        let s = parse("x = 1\n# a\n# b\ndef f(): pass\n");
        let block = gap_block(&s).expect("block");
        let comments = s.comment_ranges();
        assert_eq!(block.start(), s.text().line_start(comments[0].start()));
        assert_eq!(block.end(), comments[1].end());
    }

    #[rstest]
    #[case::no_own_line_comment("x = 1\ndef f(): pass\n")]
    #[case::trailing_comment_only("x = 1  # trail\ndef f(): pass\n")]
    fn leading_comment_block_returns_none_without_an_own_line_comment(#[case] src: &str) {
        assert!(gap_block(&parse(src)).is_none());
    }

    #[rstest]
    #[case::tight_opener_gains_a_space("x = 1  #note\n", false, Some((0, 1)))]
    #[case::settled_opener_holds("x = 1  # note\n", false, Some((1, 1)))]
    #[case::wide_opener_collapses("x = 1  #    note\n", false, Some((4, 1)))]
    #[case::empty_comment_sheds_its_run("x = 1  #   \n", false, Some((3, 0)))]
    #[case::columnar_run_holds_its_indent("#     deep\n", true, None)]
    #[case::columnar_bare_hash_still_sheds("#\n", true, Some((0, 0)))]
    #[case::exempt_leader_passes_through("x = 1  #: attribute\n", false, None)]
    fn settled_opener_reads_the_run_the_rule_settles(
        #[case] src: &str,
        #[case] columnar: bool,
        #[case] expected: Option<(usize, usize)>,
    ) {
        let source = parse(src);
        let comment = source.comment_ranges()[0];
        let read = settled_opener(&source, comment, columnar)
            .map(|(opener, settled)| (source.slice(opener).width(), settled));
        assert_eq!(read, expected);
    }

    #[rstest]
    #[case::wide_gap_and_opener("x = 1     #    note\n", settling(), 3 + 3)]
    #[case::gap_rule_off("x = 1     #    note\n", Settling { gap: None, ..settling() }, 3)]
    #[case::gap_floored("x = 1 #    note\n", Settling { gap: None, ..settling() }, -1 + 3)]
    #[case::gap_unfloored("x = 1 #    note\n", Settling { gap: None, opener: None }, 0)]
    #[case::opener_rule_off("x = 1     #    note\n", Settling { opener: None, ..settling() }, 3)]
    #[case::opener_held(
        "x = 1     #    prose: skip[normalize-comment-spacing]\n",
        settling(),
        3
    )]
    #[case::gap_held("x = 1     #    prose: skip[align-comments]\n", settling(), 3)]
    #[case::settled("x = 1  # note\n", settling(), 0)]
    fn settling_slack_reads_only_the_rules_running_on_the_line(
        #[case] src: &str,
        #[case] settling: Settling,
        #[case] expected: isize,
    ) {
        let s = parse(src);
        let comment = trailing_comment(&s, TextSize::new(0)).expect("a trailing comment");
        let gap = TextRange::new(s.ast().body[0].end(), comment.start());
        let own = TextRange::empty(TextSize::new(0));
        assert_eq!(settling.slack(&s, comment, gap, own), expected);
    }

    #[rstest]
    #[case::trailing("x = 1  # note\n", Some("# note"))]
    #[case::own_line("# note\nx = 1\n", None)]
    #[case::no_comment("x = 1\n", None)]
    fn trailing_comment_answers_only_a_comment_sharing_its_code_row(
        #[case] src: &str,
        #[case] expected: Option<&str>,
    ) {
        let source = parse(src);
        let start = source.ast().body[0].start();
        assert_eq!(
            trailing_comment(&source, start).map(|range| source.slice(range)),
            expected,
        );
    }
}
