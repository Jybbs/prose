//! The fence a class raises where its base list runs a hook no static
//! read of the module follows, so a metaclass or a `__class_getitem__`
//! reached through a compiled module bounds the run rather than joining
//! its reference graph.

use itertools::Itertools;
use ruff_python_ast::{Expr, Stmt, helpers::any_over_expr};
use rustc_hash::FxHashSet;

use super::{reach::invoked, refs::root_name};

/// The slot of every statement in `order` over `body` that fences the
/// run, being a class whose base list runs a hook this module cannot
/// read. Nothing seated above such a class may sort below it, whereas a
/// definition seated below stays free to sort.
pub(crate) fn fenced_slots(
    body: &[Stmt],
    order: &[usize],
    defined: &FxHashSet<&str>,
) -> Vec<usize> {
    order
        .iter()
        .positions(|&index| runs_opaque_code(&body[index], defined))
        .collect()
}

/// True where a class's base list runs a call or a subscript this module
/// cannot read, its chain rooting outside `defined` or in something
/// other than a name.
fn runs_opaque_code(stmt: &Stmt, defined: &FxHashSet<&str>) -> bool {
    let Stmt::ClassDef(class) = stmt else {
        return false;
    };
    class.arguments.as_deref().is_some_and(|arguments| {
        arguments.iter_source_order().any(|argument| {
            any_over_expr(argument.value(), |expr| runs_a_foreign_hook(expr, defined))
        })
    })
}

/// True where `expr` calls or subscripts something this module does not
/// define, which runs code no static read of the module reaches.
fn runs_a_foreign_hook(expr: &Expr, defined: &FxHashSet<&str>) -> bool {
    invoked(expr)
        .is_some_and(|invoked| root_name(invoked).is_none_or(|name| !defined.contains(name)))
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;
    use crate::{primitives::tiering::definition_names, testing::parse};

    #[rstest]
    #[case::imported_subscripted_base("from vendor import Generic\n\n\nclass W(Generic[str]):\n    pass\n", vec![1])]
    #[case::imported_called_base("from vendor import make\n\n\nclass W(make()):\n    pass\n", vec![1])]
    #[case::local_subscripted_base("class G:\n    pass\n\n\nclass W(G[str]):\n    pass\n", vec![])]
    #[case::plain_imported_base("from vendor import Base\n\n\nclass W(Base):\n    pass\n", vec![])]
    #[case::opaque_metaclass("from vendor import meta\n\n\nclass W(metaclass=meta()):\n    pass\n", vec![1])]
    #[case::no_class("import os\n\nVALUE = 1\n", vec![])]
    fn fenced_slots_names_only_a_hook_this_module_cannot_read(
        #[case] src: &str,
        #[case] expected: Vec<usize>,
    ) {
        let source = parse(src);
        let body = &source.ast().body;
        let order: Vec<usize> = (0..body.len()).collect();
        assert_eq!(
            fenced_slots(body, &order, &definition_names(body)),
            expected
        );
    }

    #[test]
    fn fenced_slots_reports_positions_in_the_given_order() {
        let source = parse(
            "from vendor import Generic\n\n\nclass W(Generic[str]):\n    pass\n\n\nBASE = 1\n",
        );
        let body = &source.ast().body;
        let order = [0, 2, 1];
        assert_eq!(fenced_slots(body, &order, &definition_names(body)), vec![2]);
    }
}
