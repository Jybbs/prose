//! Turns a shed decision into the edits joining or wrapping its run.

use ruff_diagnostics::Edit;
use ruff_python_ast::{AnyNodeRef, find_node::covering_node, token::TokenKind};
use ruff_source_file::LineRanges;
use ruff_text_size::{Ranged, TextRange};

use super::*;

/// Replaces each gap in `run` with its join text, folding the physical
/// lines the run continues onto one, and keeps each of `narrowing` that
/// falls inside the [`spanning_expression`] where that expression lies
/// within the rows the run joins, ascending by start.
pub(super) fn join_edits(source: &Source, run: &[Gap], narrowing: &[Edit]) -> Vec<Edit> {
    let rows = source.text().lines_range(blocks_span(run));
    let spanned = spanning_expression(source, blocks_span(run))
        .filter(|spanned| rows.contains_range(*spanned));
    let narrowed = narrowing
        .iter()
        .filter(|edit| spanned.is_some_and(|spanned| spanned.contains_range(edit.range())))
        .cloned();
    let mut edits: Vec<Edit> = run
        .iter()
        .filter_map(|gap| narrowed_replacement(source, gap.range, gap.join.to_owned()))
        .chain(narrowed)
        .collect();
    edits.sort_by_key(Ranged::start);
    edits
}

/// The text a join leaves between `token` and `next`, empty where the
/// pair abuts with no space and one space otherwise.
pub(super) fn join_text(token: TokenKind, next: TokenKind) -> &'static str {
    let abuts = token == TokenKind::Dot
        || next.is_any_newline()
        || matches!(
            next,
            TokenKind::Colon | TokenKind::Comma | TokenKind::Dot | TokenKind::Semi
        )
        || (matches!(next, TokenKind::Lpar | TokenKind::Lsqb) && ends_atom(token));
    if abuts { "" } else { " " }
}

/// Drops every backslash in `gap` along with the whitespace ahead of
/// it, keeping the line breaks the gap carries. Returns `None` where
/// the gap already reads that way.
pub(super) fn stripped_edit(source: &Source, gap: TextRange) -> Option<Edit> {
    narrowed_replacement(source, gap, stripped_gap(source, gap))
}

/// The outermost expression spanning `run` and the edits dropping the
/// run's backslashes inside it, keeping every break. The caller adds
/// the pair around that expression. Returns `None` where no expression
/// spans the run or the wrapped form reparses to a different tree.
pub(super) fn wrap_edits(
    source: &Source,
    span: TextRange,
    run: &[Gap],
) -> Option<(TextRange, Vec<Edit>)> {
    let wrapped = spanning_expression(source, span)?;
    let edits: Vec<Edit> = run
        .iter()
        .filter_map(|gap| stripped_edit(source, gap.range))
        .collect();
    let candidate = format!("({})", apply_inline_edits(source, wrapped, &edits));
    splice_preserves_tree(source, wrapped, &candidate).then_some((wrapped, edits))
}

/// The range of the outermost contiguous expression spanning `span`,
/// stopping at the first non-expression ancestor, or `None` where no
/// expression spans it.
fn spanning_expression(source: &Source, span: TextRange) -> Option<TextRange> {
    let root = AnyNodeRef::from(source.ast());
    let node = covering_node(root, span)
        .ancestors()
        .skip_while(|node| !node.is_expression())
        .take_while(|node| node.is_expression())
        .last()?;
    Some(node.range())
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;
    use crate::{primitives::inline::spliced_rows, testing::parse};

    #[rstest]
    #[case(TokenKind::Plus, TokenKind::Int, " ")]
    #[case(TokenKind::Equal, TokenKind::Lsqb, " ")]
    #[case(TokenKind::Identifier, TokenKind::Dot, "")]
    #[case(TokenKind::Dot, TokenKind::Identifier, "")]
    #[case(TokenKind::Identifier, TokenKind::Lsqb, "")]
    #[case(TokenKind::Identifier, TokenKind::Lpar, "")]
    #[case(TokenKind::Identifier, TokenKind::Comma, "")]
    #[case(TokenKind::Int, TokenKind::Newline, "")]
    fn join_text_spaces_only_where_the_pair_takes_one(
        #[case] token: TokenKind,
        #[case] next: TokenKind,
        #[case] expected: &str,
    ) {
        assert_eq!(join_text(token, next), expected);
    }

    #[rstest]
    #[case("x = 1 + \\\n    2\n", "x = 1 + 2")]
    #[case("x = 1 + \\\n    2  # note\n", "x = 1 + 2  # note")]
    fn join_edits_fold_the_run_onto_one_line(#[case] src: &str, #[case] expected: &str) {
        let source = parse(src);
        let gaps = continuation_gaps(&source);
        let edits = join_edits(&source, &gaps, &[]);
        assert_eq!(spliced_rows(&source, blocks_span(&gaps), &edits), expected);
    }

    #[test]
    fn wrap_edits_declines_a_break_no_expression_spans() {
        let source = parse("import alpha, \\\n    beta\n");
        let gaps = continuation_gaps(&source);
        assert!(wrap_edits(&source, blocks_span(&gaps), &gaps).is_none());
    }
}
