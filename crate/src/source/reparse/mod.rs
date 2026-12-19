//! Reparses only the statements a rule's edits reached and splices them
//! into the tree and token stream the source already holds.
//!
//! Each window's text parses on its own, and its statements and tokens
//! slide by the window's start into place, while everything outside a
//! window slides by its edits' delta.

mod deltas;
mod flags;
mod slide;
mod tokens;
mod window;

use ruff_diagnostics::SourceMap;
use ruff_notebook::CellOffsets;
use ruff_python_ast::token::{Token, TokenKind};
use ruff_python_parser::{ParseOptions, parse_unchecked_source};
use ruff_python_trivia::CommentRanges;
use ruff_source_file::SourceFileBuilder;
use ruff_text_size::{Ranged, TextLen, TextRange, TextSize};

use self::{deltas::Deltas, slide::Slide, tokens::Reparsed, window::Window};
use crate::{
    primitives::{range::overlaps, reserve::Weave, slots::item_covering, splice::enclosing_window},
    rules::RuleId,
    source::Source,
    suppression::{SuppressionMap, has_directive_comment},
};

/// The splice plan for a rule's edits: either a direct range-shift over
/// horizontal spaces between existing tokens with no reparsing, or the
/// reparse of each window the edits fell inside.
pub(crate) struct Splice(Plan);

enum Plan {
    Reparsed(Vec<Reparsed>),
    SpacesOnly,
}

/// `range` moved to where the woven text behind `map` holds it,
/// collapsed to an empty range where the edits swallowed it whole.
#[cfg(test)]
pub(crate) fn slid_range(map: &SourceMap, range: TextRange) -> TextRange {
    Deltas::new(map).slide_window(range)
}

#[cfg(test)]
impl Splice {
    /// Each window's span in the buffer the source holds, ascending.
    pub(crate) fn held(&self, source: &Source, map: &SourceMap) -> Vec<TextRange> {
        match &self.0 {
            Plan::Reparsed(windows) => windows.iter().map(|window| window.held).collect(),
            Plan::SpacesOnly => window::covering(source, Deltas::new(map).replaced()),
        }
    }

    /// True where the splice shifts existing tokens and AST ranges
    /// directly without reparsing.
    pub(crate) fn is_spaces_only(&self) -> bool {
        matches!(self.0, Plan::SpacesOnly)
    }

    /// Each window's span in the woven text, ascending.
    pub(crate) fn slid(&self, source: &Source, map: &SourceMap) -> Vec<TextRange> {
        match &self.0 {
            Plan::Reparsed(windows) => windows.iter().map(|window| window.slid).collect(),
            Plan::SpacesOnly => {
                let deltas = Deltas::new(map);
                window::covering(source, deltas.replaced())
                    .into_iter()
                    .map(|held| deltas.slide_window(held))
                    .collect()
            }
        }
    }
}

impl Source {
    /// True where this source's tree and token stream equal those a
    /// whole-file parse of its own text produces, every range included.
    fn matches_a_fresh_parse(&self) -> bool {
        super::parse_typed_module(self.text(), ParseOptions::from(self.source_type))
            .is_ok_and(|fresh| *self.ast() == *fresh.syntax() && self.tokens() == fresh.tokens())
    }

    /// The reparse of each statement `map` reports edited, or `None`
    /// where the splice does not apply and the caller takes its
    /// whole-file parse.
    ///
    /// A splice declines a window whose new text does not parse, a
    /// nested window landing as anything but the one statement filling
    /// it, an edit writing text no window reads, an edit changing whether
    /// the text ends on a line break, which moves the zero-width newline
    /// the lexer closes an unterminated last row with, and a notebook. A lone
    /// window that does not reparse widens outward one statement at a
    /// time. A module-body window lands as any count of statements,
    /// none included, and a window whose end moved to another depth
    /// hands the levels it moved to the `Dedent` run past it.
    pub(crate) fn splice_of(&self, text: &str, map: &SourceMap) -> Option<Splice> {
        let ends_on_a_break = |text: &str| text.ends_with(['\n', '\r']);
        if self.is_notebook() || ends_on_a_break(self.text()) != ends_on_a_break(text) {
            return None;
        }
        let deltas = Deltas::new(map);
        if self.is_spaces_only(text, &deltas) {
            return Some(Splice(Plan::SpacesOnly));
        }
        let covered: Vec<Window> = window::covering(self, deltas.replaced())
            .into_iter()
            .map(|held| Window {
                held,
                slid: deltas.slide_window(held),
            })
            .collect();
        if !deltas
            .written()
            .all(|written| item_covering(&covered, written).is_some())
        {
            return None;
        }
        let spans: Vec<TextRange> = covered.iter().map(|window| window.held).collect();
        covered
            .iter()
            .map(|&Window { held, slid }| {
                self.reparsed_window(text, held, slid)
                    .or_else(|| self.widened_window(text, held, &spans, &deltas))
            })
            .collect::<Option<Vec<_>>>()
            .map(|windows| Splice(Plan::Reparsed(windows)))
    }

    /// True where every edit in `deltas` only inserts or deletes ASCII
    /// spaces strictly between two existing tokens on the same physical
    /// line, outside interpolated strings, and never merges adjacent
    /// tokens when a gap shrinks to zero.
    fn is_spaces_only(&self, text: &str, deltas: &Deltas) -> bool {
        let old_text = self.text();
        if !deltas
            .replaced()
            .zip(deltas.written())
            .all(|(replaced, written)| {
                old_text[replaced].bytes().all(|byte| byte == b' ')
                    && text[written].bytes().all(|byte| byte == b' ')
            })
        {
            return false;
        }
        let tokens = self.tokens();
        let mut cursor = 0usize;
        for replaced in deltas.replaced() {
            let idx =
                cursor + tokens[cursor..].partition_point(|token| token.end() <= replaced.start());
            cursor = idx;
            let Some(&prev) = idx.checked_sub(1).and_then(|slot| tokens.get(slot)) else {
                return false;
            };
            let Some(&next) = tokens.get(idx) else {
                return false;
            };
            if replaced.end() > next.start() {
                return false;
            }
            if !window::is_code(prev.kind())
                || prev.kind() == TokenKind::IpyEscapeCommand
                || matches!(next.kind(), TokenKind::Indent | TokenKind::Dedent)
            {
                return false;
            }
            let gap = TextRange::new(prev.end(), next.start());
            if !old_text[gap].bytes().all(|byte| byte == b' ') {
                return false;
            }
            if self.interpolation_depth_at(prev.start()) > 0
                && self.interpolation_depth_at(next.start()) > 0
            {
                return false;
            }
            let prev_new_end = deltas.slide_token(prev.range()).end();
            let next_new_start = deltas.slide_token(next.range()).start();
            if prev_new_end == next_new_start && !lex_safe_adjacent(prev.kind(), next.kind()) {
                return false;
            }
        }
        true
    }

    /// The reparse of the innermost statement around `held` whose own
    /// slid text reparses, widening outward one statement at a time.
    /// `None` where the widening reaches the module body without
    /// reparsing, or where it would swallow another window.
    fn widened_window(
        &self,
        text: &str,
        held: TextRange,
        spans: &[TextRange],
        deltas: &Deltas,
    ) -> Option<Reparsed> {
        let mut range = held;
        while let Some(outer) = enclosing_window(self, range) {
            if spans
                .iter()
                .any(|span| *span != held && overlaps(*span, &[outer]))
            {
                return None;
            }
            range = outer;
            let window = self.reparsed_window(text, range, deltas.slide_window(range));
            if window.is_some() {
                return window;
            }
        }
        None
    }

    /// The reparse of one window, `None` where its slid text does not
    /// parse or lands as anything but the one statement filling a
    /// nested window.
    ///
    /// The window's text parses on its own from offset zero, and its
    /// tree and tokens then slide by the window's start into place in
    /// `text`.
    fn reparsed_window(&self, text: &str, held: TextRange, slid: TextRange) -> Option<Reparsed> {
        let window = &text[slid];
        let parsed = parse_unchecked_source(window, self.source_type);
        let run = window::module_level(self, held);
        let whole = TextRange::up_to(window.text_len());
        let filled = matches!(&parsed.syntax().body[..], [only] if only.range() == whole);
        if !parsed.has_valid_syntax() || !(run || filled) {
            return None;
        }
        let fresh: Vec<Token> = parsed
            .tokens()
            .before(whole.end())
            .iter()
            .map(|&token| flags::retargeted(token, token.range() + slid.start()))
            .collect();
        let delta = window::net_indent(&fresh) - window::net_indent(self.tokens().in_range(held));
        let mut body = parsed.into_syntax().body;
        slide::shift_body(&mut body, slid.start());
        Some(Reparsed {
            delta,
            fresh,
            held,
            run,
            slid,
            stmts: body.into_iter().collect(),
        })
    }

    /// This source rewritten as `text`, with `splice`'s statements
    /// grafted in and everything outside a window slid past the edits.
    /// The tree moves into the result, so a caller wanting the binding
    /// table takes the slot before this call and one replaying a
    /// rejected batch rebuilds from the entry buffer.
    ///
    /// The padding walk moves with it, every entry outside the windows
    /// slid and the entries inside them walked afresh, the outcome
    /// reported under `rule`.
    ///
    /// [`splice_of`](Self::splice_of) declines every notebook, so this
    /// path carries no cell boundaries and no cell numbering.
    pub(crate) fn spliced(
        mut self,
        text: String,
        map: &SourceMap,
        splice: Splice,
        rule: RuleId,
    ) -> Self {
        let deltas = Deltas::new(map);
        let stranded = std::mem::take(&mut self.stranded_padding);
        let stranded_carry = std::mem::take(&mut self.stranded_carry);
        let held_stranded = stranded.get().is_some() || stranded_carry.get().is_some();
        let columns = std::mem::take(&mut self.columns);
        let columns_carry = std::mem::take(&mut self.columns_carry);
        let held_columns = columns.get().is_some() || columns_carry.get().is_some();
        let interpolation_spans = std::mem::take(&mut self.interpolation_spans);
        let needs_windows = held_columns || held_stranded;

        let (
            spliced,
            line_ending,
            first_newline_end,
            comment_ranges,
            carry_suppression,
            next_stranded_carry,
            next_columns_carry,
            next_interpolation_spans,
            ast,
            held_suppression,
        ) = match splice.0 {
            Plan::SpacesOnly => {
                let spliced = tokens::shifted(self.tokens(), &deltas);
                let line_ending = self.line_ending;
                let first_newline_end = if self.first_newline_end > 0 {
                    deltas
                        .shift_before(TextSize::new(self.first_newline_end))
                        .to_u32()
                } else {
                    0
                };
                let comment_ranges = shifted_comments(&self.comment_ranges, &deltas);
                let carry_suppression = !self.suppression.has_directive_comments();
                let next_interpolation_spans = interpolation_spans.into_inner().map(|spans| {
                    spans
                        .into_iter()
                        .map(|span| deltas.slide_token(span))
                        .collect()
                });
                let held_windows: Vec<TextRange> = if needs_windows {
                    window::covering(&self, deltas.replaced())
                } else {
                    Vec::new()
                };
                let slid_windows: Vec<TextRange> = if needs_windows {
                    held_windows
                        .iter()
                        .map(|&window| deltas.slide_window(window))
                        .collect()
                } else {
                    Vec::new()
                };
                let next_columns_carry = if held_columns {
                    self.carry_columns(
                        columns,
                        columns_carry,
                        &Weave {
                            held: &held_windows,
                            map,
                            slid: &slid_windows,
                            slide_span: &|range| deltas.slide_window(range),
                            slide_stmt: &|range| Some(deltas.slide_token(range)),
                        },
                    )
                } else {
                    None
                };
                let next_stranded_carry = if held_stranded {
                    Self::carry_stranded_padding(
                        stranded,
                        stranded_carry,
                        map,
                        |range| deltas.slide_window(range),
                        &slid_windows,
                    )
                } else {
                    None
                };
                let mut ast = self.ast;
                slide::shift_module_spaces(&mut ast, &deltas);
                (
                    spliced,
                    line_ending,
                    first_newline_end,
                    comment_ranges,
                    carry_suppression,
                    next_stranded_carry,
                    next_columns_carry,
                    next_interpolation_spans,
                    ast,
                    self.suppression,
                )
            }
            Plan::Reparsed(reparsed) => {
                let spliced = tokens::spliced(self.tokens(), text.text_len(), &deltas, &reparsed);
                let (line_ending, first_newline_end) = if self.first_newline_end > 0
                    && reparsed.first().is_none_or(|window| {
                        TextSize::new(self.first_newline_end) <= window.held.start()
                    }) {
                    (self.line_ending, self.first_newline_end)
                } else {
                    super::detect_line_ending(&text, &spliced)
                };
                let (comment_ranges, any_fresh_directive) =
                    spliced_comments(&self.comment_ranges, &text, &deltas, &reparsed);
                let carry_suppression =
                    !self.suppression.has_directive_comments() && !any_fresh_directive;
                let slid_windows: Vec<TextRange> = if needs_windows {
                    reparsed.iter().map(|window| window.slid).collect()
                } else {
                    Vec::new()
                };
                let next_columns_carry = if held_columns {
                    let held_windows: Vec<TextRange> =
                        reparsed.iter().map(|window| window.held).collect();
                    self.carry_columns(
                        columns,
                        columns_carry,
                        &Weave {
                            held: &held_windows,
                            map,
                            slid: &slid_windows,
                            slide_span: &|range| deltas.slide_window(range),
                            slide_stmt: &|range| deltas.slide_stmt(range),
                        },
                    )
                } else {
                    None
                };
                let next_stranded_carry = if held_stranded {
                    Self::carry_stranded_padding(
                        stranded,
                        stranded_carry,
                        map,
                        |range| deltas.slide_window(range),
                        &slid_windows,
                    )
                } else {
                    None
                };
                let mut ast = self.ast;
                let (runs, nested): (Vec<Reparsed>, Vec<Reparsed>) =
                    reparsed.into_iter().partition(|window| window.run);
                Slide::new(
                    &deltas,
                    nested.into_iter().map(|mut window| {
                        let stmt = window
                            .stmts
                            .pop()
                            .expect("a nested window holds the one statement filling it");
                        (window.held, stmt)
                    }),
                    runs.into_iter().map(|window| (window.held, window.stmts)),
                )
                .over_module(&mut ast);
                (
                    spliced,
                    line_ending,
                    first_newline_end,
                    comment_ranges,
                    carry_suppression,
                    next_stranded_carry,
                    next_columns_carry,
                    None,
                    ast,
                    self.suppression,
                )
            }
        };

        let file = SourceFileBuilder::new(self.file.name(), text).finish();
        let suppression = if carry_suppression {
            held_suppression
        } else {
            let first_code_offset = ast.body.first().map(Ranged::start);
            Box::new(SuppressionMap::from_comments(
                &file.to_source_code(),
                &comment_ranges,
                &spliced,
                first_code_offset,
                &CellOffsets::default(),
            ))
        };
        let mut next = Self::from_indexed(
            file,
            self.source_type,
            CellOffsets::default(),
            ast,
            spliced,
            comment_ranges,
            line_ending,
            first_newline_end,
            suppression,
        );
        if let Some(spans) = next_interpolation_spans {
            let _ = next.interpolation_spans.set(spans);
        }
        next.hold_stranded_carry(next_stranded_carry, held_stranded, rule);
        next.hold_columns_carry(next_columns_carry, held_columns, rule);
        debug_assert!(
            next.matches_a_fresh_parse(),
            "the spliced tree and token stream differ from a parse of the same text",
        );
        debug_assert_eq!(
            (next.line_ending, next.first_newline_end),
            super::detect_line_ending(next.text(), next.tokens()),
            "the carried line ending differs from fresh detection",
        );
        debug_assert_eq!(
            &*next.comment_ranges,
            &*CommentRanges::from(next.tokens()),
            "the spliced comment ranges differ from a full token scan",
        );
        debug_assert_eq!(
            *next.suppression,
            SuppressionMap::from_comments(
                &next.file.to_source_code(),
                &next.comment_ranges,
                next.tokens(),
                next.ast().body.first().map(Ranged::start),
                &next.cell_offsets,
            ),
            "the carried suppression map differs from fresh construction",
        );
        next
    }
}

/// True when placing `prev` directly against `next` with zero bytes
/// between them is guaranteed to lex back into the exact same two
/// tokens.
fn lex_safe_adjacent(prev: TokenKind, next: TokenKind) -> bool {
    matches!(
        next,
        TokenKind::Rpar
            | TokenKind::Rsqb
            | TokenKind::Rbrace
            | TokenKind::Comma
            | TokenKind::Semi
            | TokenKind::Colon
            | TokenKind::Comment
            | TokenKind::Newline
            | TokenKind::NonLogicalNewline
    ) || matches!(
        prev,
        TokenKind::Lpar | TokenKind::Lsqb | TokenKind::Lbrace | TokenKind::Comma | TokenKind::Semi
    ) || (next == TokenKind::Equal
        && matches!(
            prev,
            TokenKind::Identifier
                | TokenKind::Match
                | TokenKind::Case
                | TokenKind::Type
                | TokenKind::Lazy
                | TokenKind::Rpar
                | TokenKind::Rsqb
                | TokenKind::Rbrace
        ))
        || (matches!(prev, TokenKind::Equal | TokenKind::Colon)
            && !matches!(next, TokenKind::Equal | TokenKind::EqEqual))
}

/// Shifts every comment range in `held` past `deltas` for a space-only
/// splice, where no comment is added, deleted, or modified.
fn shifted_comments(held: &CommentRanges, deltas: &Deltas) -> CommentRanges {
    let held_comments: &[TextRange] = held;
    let Some(first_edit) = deltas.first_source() else {
        return held.clone();
    };
    let split = held_comments.partition_point(|range| range.end() <= first_edit);
    let (still, moving) = held_comments.split_at(split);
    let mut out = Vec::with_capacity(held_comments.len());
    out.extend_from_slice(still);
    for &comment in moving {
        out.push(deltas.slide_token(comment));
    }
    CommentRanges::new(out)
}

/// Builds the spliced `CommentRanges` directly from the held comments
/// outside every reparsed window and the `Comment` tokens inside
/// `windows`, returning whether any freshly reparsed comment parses as a
/// suppression directive.
fn spliced_comments(
    held: &CommentRanges,
    text: &str,
    deltas: &Deltas,
    windows: &[Reparsed],
) -> (CommentRanges, bool) {
    let held_comments: &[TextRange] = held;
    let split = windows.first().map_or(held_comments.len(), |first| {
        held_comments.partition_point(|range| range.start() < first.held.start())
    });
    let (still, mut moving) = held_comments.split_at(split);
    let mut out = if held_comments.is_empty() {
        Vec::new()
    } else {
        let mut ranges = Vec::with_capacity(held_comments.len());
        ranges.extend_from_slice(still);
        ranges
    };
    let mut any_fresh_directive = false;
    for window in windows {
        let end_idx = moving.partition_point(|range| range.start() < window.held.end());
        let (ahead, rest) = moving.split_at(end_idx);
        let kept = ahead.partition_point(|range| range.start() < window.held.start());
        for &comment in &ahead[..kept] {
            out.push(deltas.slide_token(comment));
        }
        for token in &window.fresh {
            if token.kind() == TokenKind::Comment {
                let range = token.range();
                if !any_fresh_directive && has_directive_comment(&text[range]) {
                    any_fresh_directive = true;
                }
                out.push(range);
            }
        }
        moving = rest;
    }
    for &comment in moving {
        out.push(deltas.slide_token(comment));
    }
    (CommentRanges::new(out), any_fresh_directive)
}

#[cfg(test)]
mod tests {
    use rstest::rstest;
    use ruff_diagnostics::Edit;
    use ruff_python_ast::PythonVersion;

    use super::*;
    use crate::{
        config::Config,
        rules::{RuleId, prefer_fstring::PreferFstring},
        testing::{parse, range, replacement, stranding, woven},
    };

    /// `text` rewritten by `edits`, spliced where the splice applies and
    /// `None` where it declines.
    fn splice(text: &str, edits: Vec<Edit>) -> Option<Source> {
        let (rewritten, map) = woven(text, edits);
        let source = parse(text);
        let splice = source.splice_of(&rewritten, &map)?;
        Some(source.spliced(rewritten, &map, splice, RuleId::from("align-equals")))
    }

    #[test]
    fn a_spliced_source_carries_the_binding_table_forward() {
        let (text, map) = woven("x = 1\ny = 2\n", vec![replacement("  ", 1, 2)]);
        let mut source = parse("x = 1\ny = 2\n");
        source.binding_analysis();
        let bindings = source.take_binding_analysis();
        let splice = source.splice_of(&text, &map).expect("the splice applies");

        let mut next = source.spliced(text, &map, splice, RuleId::from("align-equals"));
        next.inherit(bindings, &map, RuleId::from("align-equals"), true);

        assert!(next.assert_carried_bindings_are_fresh("the spliced source"));
    }

    #[test]
    fn a_spliced_source_drops_the_fstring_forecast() {
        let text = "x = \"%s\" % (a,)\ny = 2\n";
        let fstrings = PreferFstring::from_config(&Config {
            target_version: Some(PythonVersion::PY310),
            ..Config::default()
        });
        let (rewritten, map) = woven(text, vec![replacement("22", 20, 21)]);
        let source = parse(text);
        assert!(
            !source.fstring_rewrites(fstrings).is_empty(),
            "the case holds a forecast to drop"
        );
        let splice = source
            .splice_of(&rewritten, &map)
            .expect("the splice applies");

        let next = source.spliced(rewritten, &map, splice, RuleId::from("reflow-calls"));

        assert!(next.fstring_rewrites.get().is_none());
    }

    #[rstest]
    #[case::a_gap_the_reparsed_statement_drops(
        "x = call( 1 )\ny = [ 2 ]\n",
        replacement("call(1)", 4, 13)
    )]
    #[case::a_gap_the_reparsed_statement_adds(
        "x = call(1)\ny = [ 2 ]\n",
        replacement("call( 1 )", 4, 11)
    )]
    #[case::a_gap_slid_past_the_window("x = 1\ny = [ 2 ]\n", replacement("11", 4, 5))]
    #[case::a_gap_ahead_of_the_window("x = [ 1 ]\ny = 2\n", replacement("22", 14, 15))]
    fn a_spliced_source_rebuilds_the_padding_walk_over_its_windows(
        #[case] text: &str,
        #[case] edit: Edit,
    ) {
        let stranding = stranding(true, 88);
        let (rewritten, map) = woven(text, vec![edit]);
        let source = parse(text);
        assert!(
            !source.stranded_padding(stranding).is_empty(),
            "the case holds padding to carry"
        );
        let splice = source
            .splice_of(&rewritten, &map)
            .expect("the splice applies");

        let next = source.spliced(rewritten, &map, splice, RuleId::from("reflow-calls"));

        assert!(next.assert_rebuilt_padding_is_fresh("the spliced source"));
    }

    #[test]
    fn spliced_declines_a_notebook() {
        let source = crate::testing::notebook(&["x = 1\n", "y = 2\n"]);
        let (text, map) = woven(source.text(), vec![replacement("11", 4, 5)]);

        assert!(source.splice_of(&text, &map).is_none());
    }

    #[rstest]
    #[case::the_last_row_of_an_unterminated_text(
        "x = 1\ny = 2",
        Edit::range_deletion(range(6, 11))
    )]
    #[case::the_break_closing_a_terminated_text(
        "x = 1\ny = 2\n",
        Edit::range_deletion(range(11, 12))
    )]
    fn spliced_declines_an_edit_moving_the_closing_line_break(
        #[case] text: &str,
        #[case] edit: Edit,
    ) {
        assert!(splice(text, vec![edit]).is_none());
    }

    #[rstest]
    #[case::a_window_whose_new_text_does_not_parse("x = 1\ny = 2\n", replacement("x = (", 0, 5))]
    #[case::a_nested_window_whose_widened_text_does_not_parse(
        "def f():\n    x = 1\n",
        replacement("x = (", 13, 18)
    )]
    fn spliced_declines_an_edit_no_window_carries(#[case] text: &str, #[case] edit: Edit) {
        assert!(splice(text, vec![edit]).is_none());
    }

    #[rstest]
    #[case::a_blank_line_added_between_two_definitions(
        "def a():\n    pass\n\ndef b():\n    pass\n",
        Edit::insertion("\n".to_owned(), 18u32.into())
    )]
    #[case::two_siblings_reordered(
        "def a():\n    pass\n\ndef b():\n    pass\n",
        replacement("def b():\n    pass\n\ndef a():\n    pass\n", 0, 37)
    )]
    #[case::a_statement_deleted("x = 1\ny = 2\nz = 3\n", Edit::range_deletion(range(6, 12)))]
    #[case::a_window_its_edit_emptied("x = 1\ny = 2\n", Edit::range_deletion(range(0, 5)))]
    #[case::a_statement_trailing_a_space("x = 1\ny = 2\n", replacement("x = 1 ", 0, 5))]
    #[case::a_statement_inserted_ahead_of_the_first(
        "x = 1\ny = 2\n",
        Edit::insertion("a = 0\n".to_owned(), 0u32.into())
    )]
    #[case::a_statement_inserted_past_the_last(
        "x = 1\n",
        Edit::insertion("y = 2\n".to_owned(), 6u32.into())
    )]
    #[case::an_edit_spanning_two_statements("x = 1\ny = 2\n", replacement("a = 9\nb = 8", 0, 11))]
    #[case::a_window_reparsing_to_two_statements(
        "x = 1\nz = 3\n",
        replacement("x = 1\ny = 2", 0, 5)
    )]
    #[case::a_window_whose_last_line_widened_its_indent(
        "if a:\n    x = 1\ny = 2\n",
        replacement("        x = 1", 6, 15)
    )]
    #[case::a_module_run_whose_last_line_gained_a_level(
        "x = 1\ny = 2\nz = 3\n",
        replacement("if a:\n    z = 3\n    y = 2", 6, 17)
    )]
    #[case::a_module_run_whose_last_line_lost_two_levels(
        "if a:\n    if b:\n        x = 1\ny = 2\n",
        replacement("x = 1", 0, 29)
    )]
    #[case::a_nested_window_whose_next_sibling_sits_above_depth_zero(
        "def f():\n    if a:\n        x = 1\n    y = 2\n",
        replacement("x = 1", 13, 32)
    )]
    fn spliced_reparses_a_run_of_module_siblings(#[case] text: &str, #[case] edit: Edit) {
        let (rewritten, _) = woven(text, vec![edit.clone()]);

        let next = splice(text, vec![edit]).expect("the splice applies");

        assert_eq!(next.text(), rewritten);
        assert!(next.matches_a_fresh_parse());
    }

    #[rstest]
    #[case::a_statement_no_longer_filling_its_window(
        "def f():\n    x = 1\n",
        replacement("x = 1 ", 13, 18)
    )]
    #[case::a_statement_reparsing_to_two(
        "def f():\n    x = 1\n",
        replacement("x = 1\n    y = 2", 13, 18)
    )]
    #[case::an_import_split_into_two(
        "def f():\n    import typing, operator\n",
        replacement("import typing\n    import operator", 13, 36)
    )]
    fn spliced_widens_a_lone_window_reparsing_to_more_than_its_statement(
        #[case] text: &str,
        #[case] edit: Edit,
    ) {
        let (rewritten, _) = woven(text, vec![edit.clone()]);

        let next = splice(text, vec![edit]).expect("the splice applies");

        assert_eq!(next.text(), rewritten);
        assert!(next.matches_a_fresh_parse());
    }

    #[test]
    fn spliced_takes_the_enclosing_statement_for_a_nested_gap_edit() {
        let text = "def f():\n    x = 1\n    y = 2\n";
        let (rewritten, map) = woven(text, vec![Edit::insertion("\n".to_owned(), 19u32.into())]);
        let source = parse(text);

        let splice = source
            .splice_of(&rewritten, &map)
            .expect("the splice applies");

        let Plan::Reparsed(windows) = splice.0 else {
            panic!("inserting a newline must reparse its enclosing window");
        };
        assert_eq!(windows.len(), 1);
        assert_eq!(windows[0].held, range(0, 29));
    }

    #[test]
    fn spliced_merges_every_window_a_batch_edits() {
        let edits = vec![replacement("11", 4, 5), replacement("33", 16, 17)];

        let next = splice("x = 1\ny = 2\nz = 3\n", edits).expect("the splice applies");

        assert_eq!(next.text(), "x = 11\ny = 2\nz = 33\n");
        assert!(next.matches_a_fresh_parse());
    }

    #[rstest]
    #[case::a_module_level_statement("x = 1\ny = 2\n", range(4, 5), "11")]
    #[case::a_statement_nested_in_a_definition("def f():\n    y = 2\nz = 3\n", range(17, 18), "22")]
    #[case::a_statement_holding_a_string("s = 'a'\nt = 'b'\n", range(4, 7), "'aaa'")]
    #[case::an_else_clause_beside_the_edit(
        "if a:\n    x = 1\nelse:\n    y = 2\n",
        range(30, 31),
        "22"
    )]
    #[case::an_f_string_format_spec_beside_the_edit(
        "a = 1\nb = f\"{a:>{a}}\"\n",
        range(4, 5),
        "111"
    )]
    #[case::a_module_of_one_statement_with_no_trailing_newline("x = 1", range(4, 5), "11")]
    #[case::an_insertion_at_the_statement_end("x = 1\ny = 2\n", range(5, 5), " + 2")]
    #[case::a_statement_following_a_block("if a:\n    x = 1\ny = 2\n", range(20, 21), "22")]
    #[case::a_compound_statement_as_the_window(
        "if a:\n    x = 1\nelse:\n    y = 2\n",
        range(3, 4),
        "bb"
    )]
    #[case::global_and_nonlocal_slid_past_the_edit(
        "x = 1\ndef outer():\n    global x\n    y = 0\n    def inner():\n        nonlocal y\n        y = 2\n",
        range(4, 5),
        "11"
    )]
    #[case::match_patterns_slid_past_the_edit(
        "x = 1\nmatch x:\n    case [1, *rest]:\n        pass\n    case {\"k\": v, **extra}:\n        pass\n    case other:\n        pass\n",
        range(4, 5),
        "11"
    )]
    #[case::type_parameters_slid_past_the_edit(
        "x = 1\ndef f[T, *Ts, **P](a: T) -> T:\n    return a\n",
        range(4, 5),
        "11"
    )]
    #[case::a_continuation_line_joined_onto_its_statement(
        "def f():\n    x = foo(\n        a)\n    y = 2\n",
        range(17, 32),
        "foo(a)"
    )]
    fn spliced_rewrites_the_edited_statement(
        #[case] text: &str,
        #[case] span: TextRange,
        #[case] content: &str,
    ) {
        let edit = Edit::range_replacement(content.to_owned(), span);

        let next = splice(text, vec![edit]).expect("the splice applies");

        assert!(next.text().contains(content));
        assert!(next.matches_a_fresh_parse());
    }

    #[test]
    fn spliced_merges_multiple_module_runs_changing_statement_counts() {
        let text = "a = 1\nb = 2\nc = 3\nd = 4\ne = 5\n";
        let edits = vec![
            replacement("a = 10\na2 = 11", 0, 5),
            Edit::range_deletion(range(12, 18)),
            replacement("e = 50\ne2 = 51\ne3 = 52", 24, 29),
        ];

        let next = splice(text, edits).expect("the splice applies");

        assert_eq!(
            next.text(),
            "a = 10\na2 = 11\nb = 2\nd = 4\ne = 50\ne2 = 51\ne3 = 52\n"
        );
        assert_eq!(next.ast().body.len(), 7);
        assert!(next.matches_a_fresh_parse());
    }

    #[rstest]
    #[case::comments_before_inside_and_after_window(
        "# top\nx = 1  # mid\ny = 2  # end\n",
        vec![replacement("11  # changed", 10, 18)]
    )]
    #[case::crlf_preserved_past_line_one(
        "a = 1\r\nb = 2\r\nc = 3\r\n",
        vec![replacement("22", 11, 12)]
    )]
    #[case::directive_inserted_in_window(
        "a = 1\nb = 2\n",
        vec![replacement("1  # prose: skip", 4, 5)]
    )]
    #[case::existing_suppression_rebuilt_across_splice(
        "# prose: off\na = 1\n# prose: on\nb = 2\n",
        vec![replacement("22", 35, 36)]
    )]
    fn spliced_keeps_comments_line_ending_and_suppression_exact(
        #[case] text: &str,
        #[case] edits: Vec<Edit>,
    ) {
        let next = splice(text, edits).expect("the splice applies");

        assert!(next.matches_a_fresh_parse());
        assert_eq!(
            next.line_ending(),
            super::super::detect_line_ending(next.text(), next.tokens()).0
        );
        assert_eq!(
            &**next.comment_ranges(),
            &*CommentRanges::from(next.tokens())
        );
    }

    #[rstest]
    #[case::align_equals_inserting_spaces(
        "x = 1\nlonger = 2\n",
        vec![Edit::insertion("     ".to_owned(), 1u32.into())]
    )]
    #[case::align_equals_inserting_at_zero_gap(
        "x=1\nlonger=2\n",
        vec![
            Edit::insertion("      ".to_owned(), 1u32.into()),
            Edit::insertion(" ".to_owned(), 2u32.into()),
            Edit::insertion(" ".to_owned(), 10u32.into()),
            Edit::insertion(" ".to_owned(), 11u32.into()),
        ]
    )]
    #[case::strip_stranded_bracket_and_colon_padding(
        "x = [ 1, 2 ]\ny  : int = 3\n",
        vec![
            Edit::range_deletion(range(5, 6)),
            Edit::range_deletion(range(10, 11)),
            Edit::range_deletion(range(14, 16)),
        ]
    )]
    #[case::condense_keyword_equals_to_zero_gap(
        "f(a = 1, b = 2)\n",
        vec![
            Edit::range_deletion(range(3, 4)),
            Edit::range_deletion(range(5, 6)),
            Edit::range_deletion(range(10, 11)),
            Edit::range_deletion(range(12, 13)),
        ]
    )]
    #[case::align_trailing_comments(
        "x = 1  # a\nlonger = 2  # b\n",
        vec![Edit::insertion("     ".to_owned(), 5u32.into())]
    )]
    #[case::crlf_spaces_only(
        "x = 1\r\nlonger = 2\r\n",
        vec![Edit::insertion("     ".to_owned(), 1u32.into())]
    )]
    #[case::with_existing_suppression_directive(
        "# prose: off\na = 1\n# prose: on\nx = 1\nlonger = 2\n",
        vec![Edit::insertion("     ".to_owned(), 32u32.into())]
    )]
    fn spaces_only_splice_skips_reparse_and_matches_fresh_parse(
        #[case] text: &str,
        #[case] edits: Vec<Edit>,
    ) {
        let (rewritten, map) = woven(text, edits);
        let source = parse(text);
        let splice = source
            .splice_of(&rewritten, &map)
            .expect("the splice applies");
        assert!(
            splice.is_spaces_only(),
            "expected SpacesOnly fast path for {text:?} -> {rewritten:?}"
        );

        let next = source.spliced(
            rewritten.clone(),
            &map,
            splice,
            RuleId::from("align-equals"),
        );

        assert_eq!(next.text(), rewritten);
        assert!(next.matches_a_fresh_parse());
    }

    #[rstest]
    #[case::leading_indentation("def f():\n    x = 1\n", vec![Edit::insertion("    ".to_owned(), 9u32.into())])]
    #[case::debug_fstring("s = f\"{x = }\"\n", vec![Edit::range_deletion(range(8, 9))])]
    #[case::merges_two_names("x = a or b\n", vec![Edit::range_deletion(range(5, 6))])]
    #[case::merges_empty_strings("s = \"\" \"\"\n", vec![Edit::range_deletion(range(6, 7))])]
    #[case::merges_int_and_dot("x = 1 .real\n", vec![Edit::range_deletion(range(5, 6))])]
    #[case::merges_keywords("def f(x):\n    return not x\n", vec![Edit::range_deletion(range(20, 21))])]
    #[case::merges_strings("s = \"a\" \"b\"\n", vec![Edit::range_deletion(range(7, 8))])]
    #[case::backslash_continuation("x = 1 \\\n    + 2\n", vec![Edit::insertion(" ".to_owned(), 7u32.into())])]
    #[case::inside_string_literal("s = \"a  b\"\n", vec![Edit::range_deletion(range(6, 7))])]
    #[case::trailing_space_on_comment("x = 1  # c\n", vec![Edit::insertion(" ".to_owned(), 10u32.into())])]
    fn unsafe_space_edits_decline_spaces_only_fast_path(
        #[case] text: &str,
        #[case] edits: Vec<Edit>,
    ) {
        let (rewritten, map) = woven(text, edits);
        let source = parse(text);
        if let Some(splice) = source.splice_of(&rewritten, &map) {
            assert!(
                !splice.is_spaces_only(),
                "must not take SpacesOnly for {text:?} -> {rewritten:?}"
            );
            let next = source.spliced(rewritten, &map, splice, RuleId::from("align-equals"));
            assert!(next.matches_a_fresh_parse());
        }
    }

    #[rstest]
    #[case::stars(TokenKind::Star, TokenKind::Star, false)]
    #[case::arrow(TokenKind::Minus, TokenKind::Greater, false)]
    #[case::walrus(TokenKind::Colon, TokenKind::Equal, false)]
    #[case::eq_equal(TokenKind::Equal, TokenKind::Equal, false)]
    #[case::prefix_string(TokenKind::Identifier, TokenKind::String, false)]
    #[case::int_dot(TokenKind::Int, TokenKind::Dot, false)]
    #[case::open_paren_name(TokenKind::Lpar, TokenKind::Identifier, true)]
    #[case::name_close_paren(TokenKind::Identifier, TokenKind::Rpar, true)]
    #[case::name_colon(TokenKind::Identifier, TokenKind::Colon, true)]
    #[case::name_equal(TokenKind::Identifier, TokenKind::Equal, true)]
    #[case::equal_int(TokenKind::Equal, TokenKind::Int, true)]
    fn lex_safe_adjacent_guards_token_merges(
        #[case] prev: TokenKind,
        #[case] next: TokenKind,
        #[case] expected: bool,
    ) {
        assert_eq!(lex_safe_adjacent(prev, next), expected);
    }
}
