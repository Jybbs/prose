//! Reparse-and-compare oracles a rule runs before committing a rewrite
//! it cannot otherwise validate. `splice_parses` reports whether the
//! candidate parses at all and `splice_preserves_tree` whether it
//! reparses to the same statement tree. `reparse_window` narrows the
//! slice a `splice_parses` caller passes to the innermost statement
//! covering the rewrite, while `splice_preserves_tree` reparses that
//! statement under an `if 1:` header at its own indent.

use ruff_diagnostics::Edit;
use ruff_python_ast::{ModModule, Stmt, comparable::ComparableStmt};
use ruff_python_parser::{Parsed, parse_module};
use ruff_python_trivia::indentation_at_offset;
use ruff_text_size::{Ranged, TextRange};

use crate::{
    primitives::{
        decorator::is_decorated, edit::apply_inline_edits_mapped, scope::sub_bodies,
        slots::item_covering,
    },
    source::Source,
};

/// The narrowest window a splice over `range` reparses within, `None`
/// where no single statement covers it and the module is the window.
pub(crate) fn covering_window(source: &Source, range: TextRange) -> Option<TextRange> {
    covering_statement(&source.ast().body, range).map(Ranged::range)
}

/// The narrowest window a splice over `range` reparses within, the
/// innermost statement covering it or the whole module where none
/// does.
pub(super) fn reparse_window(source: &Source, range: TextRange) -> TextRange {
    covering_window(source, range).unwrap_or_else(|| source.module_range())
}

/// Reports whether splicing `replacement` into `outer` at `inner`
/// yields source that `parse` accepts, the round-trip a rule runs
/// before committing a rewrite it cannot otherwise validate.
pub(crate) fn splice_parses<T, E>(
    source: &Source,
    outer: TextRange,
    inner: TextRange,
    replacement: &str,
    parse: impl Fn(&str) -> Result<T, E>,
) -> bool {
    splice_reparse(source, outer, inner, replacement, parse).is_ok()
}

/// Reports whether splicing `replacement` over `range` reparses to the
/// same statement tree, the round-trip a rule runs before committing a
/// rewrite that must not change semantics. The window is the innermost
/// statement covering `range`, reparsed under an `if 1:` header that
/// restores its indent. Where that statement opens its line at column
/// zero or after other text, the window is the one [`covering_statement`] picks,
/// widening to the whole module where no single statement covers it.
pub(crate) fn splice_preserves_tree(source: &Source, range: TextRange, replacement: &str) -> bool {
    let Some((stmt, indent)) = indented_statement(source, range) else {
        return tree_preserved(source, range, |window| {
            splice_reparse(source, window, range, replacement, parse_module).ok()
        });
    };
    let original = ComparableStmt::from(stmt);
    splice_reparse(source, stmt.range(), range, replacement, |text| {
        parse_module(&format!("if 1:\n{indent}{text}"))
    })
    .is_ok_and(|reparsed| match reparsed.syntax().body.as_slice() {
        [Stmt::If(header)] if header.elif_else_clauses.is_empty() => {
            matches!(header.body.as_slice(), [only] if ComparableStmt::from(only) == original)
        }
        _ => false,
    })
}

/// [`splice_preserves_tree`] for the `edits` landing together, ascending
/// by start, over the window `range` selects. Each edit inside the window
/// applies, so a removal is read beside every other the same pass makes.
/// Edits that overlap inside the window answer false.
pub(crate) fn edits_preserve_tree(source: &Source, range: TextRange, edits: &[Edit]) -> bool {
    tree_preserved(source, range, |window| {
        let (text, _) = apply_inline_edits_mapped(source, window, edits)?;
        parse_module(&text).ok()
    })
}

/// True where `reparse` over the window covering `range` yields the
/// statement tree the source holds there.
fn tree_preserved(
    source: &Source,
    range: TextRange,
    reparse: impl FnOnce(TextRange) -> Option<Parsed<ModModule>>,
) -> bool {
    let body = &source.ast().body;
    let covering = covering_statement(body, range);
    let window = covering.map_or_else(|| source.module_range(), Ranged::range);
    let before = covering.map_or(body.as_slice(), std::slice::from_ref);
    let Some(reparsed) = reparse(window) else {
        return false;
    };
    before.iter().map(ComparableStmt::from).eq(reparsed
        .syntax()
        .body
        .iter()
        .map(ComparableStmt::from))
}

/// The innermost statement whose own range holds `range` with room to
/// spare, the statement a window whose own slice does not reparse
/// widens to. `None` where the module body holds `range` directly.
pub(crate) fn enclosing_window(source: &Source, range: TextRange) -> Option<TextRange> {
    covering_chain(&source.ast().body, range)
        .take_while(|stmt| stmt.range() != range)
        .last()
        .map(Ranged::range)
}

/// The innermost statement whose own range covers `range` and whose
/// slice reparses on its own, descending through the sub-bodies each
/// covering statement opens. `None` where no module-body statement
/// covers it.
fn covering_statement(body: &[Stmt], range: TextRange) -> Option<&Stmt> {
    let mut chain = covering_chain(body, range);
    let outermost = chain.next()?;
    Some(
        chain
            .filter(|stmt| slices_cleanly(stmt))
            .last()
            .unwrap_or(outermost),
    )
}

/// Each statement covering `range`, from the module-body statement
/// inward through the sub-bodies each one opens.
fn covering_chain(body: &[Stmt], range: TextRange) -> impl Iterator<Item = &Stmt> {
    std::iter::successors(item_covering(body, range), move |stmt| {
        sub_bodies(stmt)
            .into_iter()
            .find_map(|(nested, _)| item_covering(nested, range))
    })
}

/// The innermost statement covering `range`, paired with the spaces and
/// tabs ahead of it on its own line. `None` where no module-body statement
/// covers `range`, or where the statement opens its line at column zero
/// or after other text.
fn indented_statement(source: &Source, range: TextRange) -> Option<(&Stmt, &str)> {
    let stmt = covering_chain(&source.ast().body, range).last()?;
    indentation_at_offset(stmt.start(), source.text())
        .filter(|indent| {
            !indent.is_empty() && indent.bytes().all(|byte| matches!(byte, b' ' | b'\t'))
        })
        .map(|indent| (stmt, indent))
}

/// True where a slice taken from `stmt`'s own start reparses on its
/// own. That slice drops the indent the first line carries, which every
/// deeper line survives, whereas a line back at the column the first
/// one just left no longer lines up. A second clause keyword sits at
/// that column, as `elif`, `else`, `except` and `finally` each do, and
/// so does the `def` or `class` line under a decorator.
fn slices_cleanly(stmt: &Stmt) -> bool {
    !is_decorated(stmt) && sub_bodies(stmt).len() <= 1
}

/// Splices `replacement` into `outer` at `inner` and returns the parsed
/// result, the shared body under [`splice_parses`] and
/// [`splice_preserves_tree`].
fn splice_reparse<T, E>(
    source: &Source,
    outer: TextRange,
    inner: TextRange,
    replacement: &str,
    parse: impl Fn(&str) -> Result<T, E>,
) -> Result<T, E> {
    let candidate = format!(
        "{}{replacement}{}",
        source.slice(TextRange::new(outer.start(), inner.start())),
        source.slice(TextRange::new(inner.end(), outer.end())),
    );
    parse(&candidate)
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;
    use crate::testing::{parse, range};

    /// A class whose decorated method carries a grouping parenthesis
    /// pair in its signature, putting the pair inside a statement whose
    /// `def` line sits at the column its decorator holds.
    const DECORATED_DEF_PAREN: &str = "class C:\n    @d\n    def m(x=(1)):\n        pass\n";

    /// A module whose `if` carries an `else` clause and a grouping
    /// parenthesis pair in its test, putting the pair inside a
    /// statement whose `else` sits at the column the `if` holds.
    const ELSE_CLAUSE_PAREN: &str =
        "def f():\n    if (x):\n        pass\n    else:\n        pass\n";

    /// A module whose grouping parenthesis pair sits inside its first
    /// statement, the boundary `item_covering`'s partition point
    /// resolves at index zero.
    const LEADING_PAREN: &str = "def f():\n    return (1)\nx = 1\n";

    /// A module whose second statement wraps a grouping parenthesis
    /// pair inside its body, so the descent runs one level past the
    /// module body.
    const NESTED_PAREN: &str = "x = 1\ndef f():\n    return (1)\n";

    /// A module whose grouping parenthesis pair sits in an `if` body
    /// written on the header's own line, after text other than indent.
    const SAME_LINE_BODY_PAREN: &str = "if x: y = (1)\n";

    /// A module whose grouping parenthesis pair sits in a body indented
    /// by one tab.
    const TAB_INDENT_PAREN: &str = "def f():\n\treturn (1)\n";

    /// A module whose grouping parenthesis pair sits two suites deep,
    /// so the descent runs past the `def` and then past the `if`.
    const TWICE_NESTED_PAREN: &str = "def f():\n    if x:\n        return (1)\n";

    /// The `(1)` span inside `text`, its opener the last in the module
    /// since the `def` header carries the first.
    fn paren_pair(text: &str) -> TextRange {
        let open = u32::try_from(text.rfind('(').expect("a paren")).expect("fits");
        range(open, open + 3)
    }

    /// The `return` statement holding the `(1)` pair, reached by
    /// following the first sub-body of each statement in turn.
    fn innermost_return(source: &Source, index: usize) -> TextRange {
        let mut stmt = &source.ast().body[index];
        while let Some(&(nested, _)) = sub_bodies(stmt).first() {
            stmt = &nested[0];
        }
        stmt.range()
    }

    #[test]
    fn covering_statement_answers_none_for_a_range_spanning_two_statements() {
        let source = parse("x = 1\ny = 2\n");

        assert!(covering_statement(&source.ast().body, range(0, 11)).is_none());
    }

    #[rstest]
    #[case::decorated_definition(DECORATED_DEF_PAREN)]
    #[case::second_clause(ELSE_CLAUSE_PAREN)]
    fn covering_statement_declines_a_statement_whose_slice_would_not_reparse(#[case] text: &str) {
        let source = parse(text);

        let stmt = covering_statement(&source.ast().body, paren_pair(text))
            .expect("the module statement covers it");

        assert_eq!(stmt.range(), source.ast().body[0].range());
    }

    #[rstest]
    #[case(NESTED_PAREN, 1)]
    #[case(LEADING_PAREN, 0)]
    #[case(TWICE_NESTED_PAREN, 0)]
    fn covering_statement_descends_to_the_innermost_statement_holding_a_nested_range(
        #[case] text: &str,
        #[case] index: usize,
    ) {
        let source = parse(text);

        let stmt =
            covering_statement(&source.ast().body, paren_pair(text)).expect("the return covers it");

        assert_eq!(stmt.range(), innermost_return(&source, index));
    }

    #[test]
    fn reparse_window_narrows_to_the_innermost_statement_covering_the_range() {
        let source = parse(NESTED_PAREN);

        assert_eq!(
            reparse_window(&source, paren_pair(NESTED_PAREN)),
            innermost_return(&source, 1),
        );
    }

    #[test]
    fn reparse_window_widens_to_the_module_for_an_uncovered_range() {
        let source = parse("x = 1\ny = 2\n");

        assert_eq!(
            reparse_window(&source, source.module_range()),
            source.module_range(),
        );
    }

    #[rstest]
    #[case::same_tree("1", true)]
    #[case::changed_tree("2", false)]
    fn splice_preserves_tree_reads_the_statement_covering_the_range(
        #[case] replacement: &str,
        #[case] preserved: bool,
    ) {
        let source = parse(NESTED_PAREN);

        assert_eq!(
            splice_preserves_tree(&source, paren_pair(NESTED_PAREN), replacement),
            preserved,
        );
    }

    #[rstest]
    #[case::nested_unparsable(NESTED_PAREN, "(")]
    #[case::nested_split(NESTED_PAREN, "1)\n    y = (2")]
    #[case::module_unparsable("x = (1)\n", "(")]
    fn splice_preserves_tree_rejects_a_splice_that_breaks_or_splits_the_statement(
        #[case] text: &str,
        #[case] replacement: &str,
    ) {
        let source = parse(text);

        assert!(!splice_preserves_tree(
            &source,
            paren_pair(text),
            replacement
        ));
    }

    #[test]
    fn enclosing_window_stops_short_of_the_statement_equal_to_the_range() {
        let source = parse(NESTED_PAREN);
        let body = &source.ast().body;
        let ret = innermost_return(&source, 1);

        assert_eq!(
            enclosing_window(&source, paren_pair(NESTED_PAREN)),
            Some(ret)
        );
        assert_eq!(enclosing_window(&source, ret), Some(body[1].range()));
        assert_eq!(enclosing_window(&source, body[0].range()), None);
    }

    #[rstest]
    #[case::second_clause(ELSE_CLAUSE_PAREN, Some("    "))]
    #[case::decorated_definition(DECORATED_DEF_PAREN, Some("    "))]
    #[case::tab_indent(TAB_INDENT_PAREN, Some("\t"))]
    #[case::mixed_indent("def f():\n\t    return (1)\n", Some("\t    "))]
    #[case::same_line_body(SAME_LINE_BODY_PAREN, None)]
    #[case::semicolon_joined("def f():\n    x = 1; y = (1)\n", None)]
    #[case::module_body("x = (1)\n", None)]
    fn indented_statement_reads_the_indent_leading_the_innermost_statement(
        #[case] text: &str,
        #[case] indent: Option<&str>,
    ) {
        let source = parse(text);

        assert_eq!(
            indented_statement(&source, paren_pair(text)).map(|(_, indent)| indent),
            indent,
        );
    }

    #[rstest]
    #[case::second_clause(ELSE_CLAUSE_PAREN, "x", true)]
    #[case::second_clause_changed(ELSE_CLAUSE_PAREN, "y", false)]
    #[case::decorated_definition(DECORATED_DEF_PAREN, "1", true)]
    #[case::decorated_definition_changed(DECORATED_DEF_PAREN, "2", false)]
    #[case::tab_indent(TAB_INDENT_PAREN, "1", true)]
    #[case::same_line_body(SAME_LINE_BODY_PAREN, "1", true)]
    #[case::same_line_body_changed(SAME_LINE_BODY_PAREN, "2", false)]
    fn splice_preserves_tree_reparses_the_innermost_statement_at_its_indent(
        #[case] text: &str,
        #[case] replacement: &str,
        #[case] preserved: bool,
    ) {
        let source = parse(text);

        assert_eq!(
            splice_preserves_tree(&source, paren_pair(text), replacement),
            preserved,
        );
    }

    #[rstest]
    #[case::same_tree("x = 1\ny = 2\n", true)]
    #[case::changed_tree("x = 1\ny = 3\n", false)]
    fn splice_preserves_tree_widens_to_the_module_for_an_uncovered_range(
        #[case] replacement: &str,
        #[case] preserved: bool,
    ) {
        let source = parse("x = 1\ny = 2\n");

        assert_eq!(
            splice_preserves_tree(&source, source.module_range(), replacement),
            preserved,
        );
    }
}
