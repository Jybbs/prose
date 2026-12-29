//! The body scope a statement sits in (module, class, or function), the
//! sub-bodies a compound statement opens, and whether those sub-bodies
//! keep the order written under a `# prose: keep` class header.

use std::borrow::Cow;

use ruff_diagnostics::Edit;
use ruff_python_ast::{ExceptHandler, Stmt};
use ruff_text_size::{Ranged, TextRange};
use smallvec::SmallVec;

use crate::{
    primitives::{comments::class_keeps_order, edit::splice_bodies},
    source::Source,
};

#[derive(Clone, Copy, Eq, PartialEq)]
pub(crate) enum BodyScope {
    Class,
    Function,
    Module,
}

/// The `(body, outer)` pairs a statement opens, inline up to the four
/// arms every shape but a long `try`, `if` chain, or `match` carries.
type SubBodies<'a> = SmallVec<(&'a [Stmt], TextRange), 4>;

/// Returns the body and scope a class or function definition opens.
/// `None` for every other statement.
pub(crate) fn scoped_body(stmt: &Stmt) -> Option<(&[Stmt], BodyScope)> {
    match stmt {
        Stmt::ClassDef(c) => Some((&c.body, BodyScope::Class)),
        Stmt::FunctionDef(f) => Some((&f.body, BodyScope::Function)),
        _ => None,
    }
}

/// `block` with each sub-body of the compound `stmt` rewritten through
/// `rewrite_body` and spliced back around `leaf_edits`.
pub(crate) fn splice_compound_arms<'src>(
    source: &'src Source,
    stmt: &'src Stmt,
    block: TextRange,
    leaf_edits: &[Edit],
    mut rewrite_body: impl FnMut(&'src [Stmt], TextRange) -> (Cow<'src, str>, TextRange),
) -> Cow<'src, str> {
    let bodies = compound_sub_bodies(stmt)
        .into_iter()
        .map(|(body, outer)| rewrite_body(body, outer));
    splice_bodies(source, block, bodies, leaf_edits)
}

/// Returns the body and enclosing range of every direct sub-body a
/// statement opens, the class- or function-definition suite and each arm
/// of a compound statement alike.
pub(crate) fn sub_bodies(stmt: &Stmt) -> SubBodies<'_> {
    if let Some((body, _)) = scoped_body(stmt) {
        return SubBodies::from([(body, stmt.range())]);
    }
    compound_sub_bodies(stmt)
}

/// True when the sub-bodies `stmt` opens keep the order written, given
/// `inherited` for the body holding `stmt`. A class reads its own header
/// per [`class_keeps_order`], a function returns `false`, and the arms
/// of every other statement take `inherited`.
pub(crate) fn sub_bodies_keep_order(source: &Source, stmt: &Stmt, inherited: bool) -> bool {
    match stmt {
        Stmt::ClassDef(class) => class_keeps_order(source, class),
        Stmt::FunctionDef(_) => false,
        _ => inherited,
    }
}

/// Returns one `(body, outer)` pair per non-empty sub-body of a compound
/// statement. `outer` carries the enclosing arm's range, which bounds a
/// leading-comment scan for the body's first item.
fn compound_sub_bodies(stmt: &Stmt) -> SubBodies<'_> {
    let mut bodies: SubBodies<'_> = match stmt {
        Stmt::For(s) => {
            SubBodies::from([(s.body.as_slice(), s.range), (s.orelse.as_slice(), s.range)])
        }
        Stmt::If(s) => std::iter::once((s.body.as_slice(), s.range))
            .chain(
                s.elif_else_clauses
                    .iter()
                    .map(|c| (c.body.as_slice(), c.range)),
            )
            .collect(),
        Stmt::Match(s) => s
            .cases
            .iter()
            .map(|c| (c.body.as_slice(), c.range))
            .collect(),
        Stmt::Try(s) => std::iter::once((s.body.as_slice(), s.range))
            .chain(
                s.handlers
                    .iter()
                    .map(|ExceptHandler::ExceptHandler(h)| (h.body.as_slice(), h.range)),
            )
            .chain([
                (s.orelse.as_slice(), s.range),
                (s.finalbody.as_slice(), s.range),
            ])
            .collect(),
        Stmt::While(s) => {
            SubBodies::from([(s.body.as_slice(), s.range), (s.orelse.as_slice(), s.range)])
        }
        Stmt::With(s) => SubBodies::from([(s.body.as_slice(), s.range)]),
        _ => SubBodies::new(),
    };
    bodies.retain(|(body, _)| !body.is_empty());
    bodies
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;
    use crate::testing::parse;

    #[rstest]
    #[case("for i in items:\n    a = 1\n", 1)]
    #[case("try:\n    a = 1\nexcept ValueError:\n    b = 2\n", 2)]
    #[case("while flag:\n    a = 1\n", 1)]
    fn compound_sub_bodies_drops_an_absent_arm(#[case] src: &str, #[case] arms: usize) {
        let source = parse(src);
        assert_eq!(compound_sub_bodies(&source.ast().body[0]).len(), arms);
    }
}
