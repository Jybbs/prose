//! The dict literals whose every use is a lookup, the only literals
//! `alphabetize-siblings` sorts. A literal used in place is a lookup as
//! `{...}[k]`, `{...}.get`, `k in {...}`, or `k not in {...}`. A
//! literal bound once to a name through `name = {...}` or
//! `name: T = {...}` sorts where each read of that binding in the file
//! is a subscript load, store, or delete, `.get`, `in` or `not in`,
//! `len`, or `sorted`. A binding in a class body, one `__all__` lists,
//! one a `nonlocal` or `del` statement names, and one written again,
//! through `global` included, keep the order written, as every other
//! literal does.

use ruff_python_ast::{
    CmpOp, Expr, Stmt,
    statement_visitor::{StatementVisitor, walk_stmt},
    visitor::{Visitor as AstVisitor, walk_expr},
};
use ruff_text_size::{Ranged, TextRange, TextSize};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::{
    primitives::{
        binding::{BindingAnalysis, single_name_assignment},
        dunder_all::DunderAll,
    },
    source::Source,
};

/// Single-name dict assignments (carrying at least two entries) and
/// `nonlocal` declarations gathered in one statement walk.
#[derive(Default)]
struct DictBindings<'a> {
    bound: FxHashMap<TextSize, TextRange>,
    bound_names: FxHashSet<&'a str>,
    nonlocal: FxHashSet<&'a str>,
}

impl<'a> StatementVisitor<'a> for DictBindings<'a> {
    fn visit_stmt(&mut self, stmt: &'a Stmt) {
        if let Some((target, value)) = single_name_assignment(stmt)
            && let Some(dict) = value.and_then(Expr::as_dict_expr)
            && dict.len() >= 2
        {
            self.bound.insert(target.start(), dict.range());
            self.bound_names.insert(target.id.as_str());
        } else if let Some(nonlocal) = stmt.as_nonlocal_stmt() {
            self.nonlocal
                .extend(nonlocal.names.iter().map(|name| name.as_str()));
        }
        walk_stmt(self, stmt);
    }
}

/// The subjects of every lookup a walk reaches, a name as its offset and
/// a dict literal used in place as its range.
struct Lookups<'a> {
    bound_names: &'a FxHashSet<&'a str>,
    in_place: FxHashSet<TextRange>,
    len_unbound: bool,
    names: FxHashSet<TextSize>,
    sorted_unbound: bool,
}

impl Lookups<'_> {
    /// Records `subject` when it is an in-place multi-entry dict
    /// literal or a name bound to one.
    fn record_subject(&mut self, subject: &Expr) {
        match subject {
            Expr::Dict(dict) if dict.len() >= 2 => {
                self.in_place.insert(dict.range());
            }
            Expr::Name(name) if self.bound_names.contains(name.id.as_str()) => {
                self.names.insert(name.start());
            }
            _ => {}
        }
    }
}

impl<'a> AstVisitor<'a> for Lookups<'_> {
    fn visit_expr(&mut self, expr: &'a Expr) {
        match expr {
            Expr::Subscript(subscript) => self.record_subject(&subscript.value),
            Expr::Attribute(attribute) if attribute.attr.as_str() == "get" => {
                self.record_subject(&attribute.value);
            }
            Expr::Compare(compare) => {
                for (op, right) in compare.ops.iter().zip(compare.comparators()) {
                    if matches!(op, CmpOp::In | CmpOp::NotIn) {
                        self.record_subject(right);
                    }
                }
            }
            Expr::Call(call)
                if !self.bound_names.is_empty()
                    && let [Expr::Name(name)] = &*call.arguments.args
                    && self.bound_names.contains(name.id.as_str())
                    && call.func.as_name_expr().is_some_and(|func| {
                        (func.id.as_str() == "len" && self.len_unbound)
                            || (func.id.as_str() == "sorted" && self.sorted_unbound)
                    }) =>
            {
                self.names.insert(name.start());
            }
            _ => {}
        }
        walk_expr(self, expr);
    }
}

/// The ranges of the dict literals in `source` whose every use is a
/// lookup, per the module doc.
pub(crate) fn lookup_dicts(source: &Source) -> FxHashSet<TextRange> {
    let body = &source.ast().body;
    let mut dict_bindings = DictBindings::default();
    dict_bindings.visit_body(body);
    let bindings: Option<&BindingAnalysis> =
        (!dict_bindings.bound.is_empty()).then(|| source.binding_analysis());
    let star_bound = bindings.is_some_and(|b| b.binds_name("*"));
    let mut lookups = Lookups {
        bound_names: &dict_bindings.bound_names,
        in_place: FxHashSet::default(),
        len_unbound: bindings.is_some_and(|b| !star_bound && !b.binds_name("len")),
        names: FxHashSet::default(),
        sorted_unbound: bindings.is_some_and(|b| !star_bound && !b.binds_name("sorted")),
    };
    lookups.visit_body(body);
    let mut sorted = lookups.in_place;
    let Some(bindings) = bindings else {
        return sorted;
    };
    let exports = DunderAll::of(source);
    sorted.extend(bindings.sole_writes().filter_map(|(write, binding)| {
        let dict = *dict_bindings.bound.get(&write)?;
        let name = bindings.binding_name(binding);
        let escapes = dict_bindings.nonlocal.contains(name)
            || bindings.is_deleted(name)
            || (bindings.at_module_scope(binding) && exports.exports(name))
            || !bindings
                .read_offsets(binding)
                .iter()
                .all(|read| lookups.names.contains(read));
        (!escapes).then_some(dict)
    }));
    sorted
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;
    use crate::testing::{at, parse};

    #[test]
    fn lookup_dicts_skips_empty_bound_dict_while_keeping_in_place_lookup() {
        let source = parse("empty = {}\nx = {'b': 1, 'a': 2}[k]\n");
        let dict = at(source.text(), "{'b': 1, 'a': 2}");
        assert!(lookup_dicts(&source).contains(&dict));
    }

    #[rstest]
    #[case::annotated("D: dict = {'b': 1, 'a': 2}\nx = D['a']\n")]
    #[case::contained("D = {'b': 1, 'a': 2}\nx = 'a' in D\n")]
    #[case::deleted_key("D = {'b': 1, 'a': 2}\ndel D['a']\n")]
    #[case::function_local("def f(k):\n    D = {'b': 1, 'a': 2}\n    return D[k]\n")]
    #[case::get("D = {'b': 1, 'a': 2}\nx = D.get('a')\n")]
    #[case::get_uncalled("D = {'b': 1, 'a': 2}\nx = max(xs, key=D.get)\n")]
    #[case::global_read("D = {'b': 1, 'a': 2}\n\n\ndef f():\n    global D\n    return D['a']\n")]
    #[case::in_place_contained("x = k in {'b': 1, 'a': 2}\n")]
    #[case::in_place_get("x = {'b': 1, 'a': 2}.get(k)\n")]
    #[case::in_place_not_contained("x = k not in {'b': 1, 'a': 2}\n")]
    #[case::in_place_subscript("x = {'b': 1, 'a': 2}[k]\n")]
    #[case::len("D = {'b': 1, 'a': 2}\nx = len(D)\n")]
    #[case::local_named_in_all(
        "__all__ = ['D']\n\n\ndef f(k):\n    D = {'b': 1, 'a': 2}\n    return D[k]\n"
    )]
    #[case::not_contained("D = {'b': 1, 'a': 2}\nx = 'a' not in D\n")]
    #[case::read_from_a_function("D = {'b': 1, 'a': 2}\n\n\ndef f(k):\n    return D[k]\n")]
    #[case::shadowed_by_a_parameter("D = {'b': 1, 'a': 2}\n\n\ndef f(D):\n    return list(D)\n")]
    #[case::sorted("D = {'b': 1, 'a': 2}\nx = sorted(D)\n")]
    #[case::sorted_with_a_key("D = {'b': 1, 'a': 2}\nx = sorted(D, key=D.get)\n")]
    #[case::stored("D = {'b': 1, 'a': 2}\nD['c'] = 3\n")]
    #[case::subscript("D = {'b': 1, 'a': 2}\nx = D['a']\n")]
    #[case::unread("D = {'b': 1, 'a': 2}\n")]
    #[case::unread_public_beside_all("__all__ = ['E']\nD = {'b': 1, 'a': 2}\nE = 1\n")]
    fn lookup_dicts_sorts_a_dict_every_use_looks_up(#[case] src: &str) {
        let source = parse(src);
        let dict = at(source.text(), "{'b': 1, 'a': 2}");
        assert!(lookup_dicts(&source).contains(&dict));
    }

    #[rstest]
    #[case::aliased("D = {'b': 1, 'a': 2}\nE = D\n")]
    #[case::attribute("self.d = {'b': 1, 'a': 2}\n")]
    #[case::augmented("D = {'b': 1, 'a': 2}\nD |= {'c': 3}\n")]
    #[case::chained("D = E = {'b': 1, 'a': 2}\nx = D['a']\n")]
    #[case::class_body("class K:\n    D = {'b': 1, 'a': 2}\n")]
    #[case::compared("D = {'b': 1, 'a': 2}\nx = D == {}\n")]
    #[case::compared_on_the_right("D = {'b': 1, 'a': 2}\nx = other == D\n")]
    #[case::comprehended("D = {'b': 1, 'a': 2}\nx = [k for k in D]\n")]
    #[case::deleted("D = {'b': 1, 'a': 2}\ndel D\n")]
    #[case::double_star("D = {'b': 1, 'a': 2}\nf(**D)\n")]
    #[case::formatted("D = {'b': 1, 'a': 2}\nx = f'{D}'\n")]
    #[case::global_rebound("D = {'b': 1, 'a': 2}\n\n\ndef f():\n    global D\n    D = {}\n")]
    #[case::in_place_call("f({'b': 1, 'a': 2})\n")]
    #[case::in_place_items("x = {'b': 1, 'a': 2}.items()\n")]
    #[case::in_place_left_of_in("x = {'b': 1, 'a': 2} in xs\n")]
    #[case::in_place_len("x = len({'b': 1, 'a': 2})\n")]
    #[case::in_place_sorted("x = sorted({'b': 1, 'a': 2})\n")]
    #[case::items("D = {'b': 1, 'a': 2}\nx = D.items()\n")]
    #[case::iterated("D = {'b': 1, 'a': 2}\nfor k in D:\n    pass\n")]
    #[case::iterator("D = {'b': 1, 'a': 2}\nx = next(iter(D))\n")]
    #[case::json("import json\nD = {'b': 1, 'a': 2}\nx = json.dumps(D)\n")]
    #[case::keys("D = {'b': 1, 'a': 2}\nx = D.keys()\n")]
    #[case::len_shadowed("len = size\nD = {'b': 1, 'a': 2}\nx = len(D)\n")]
    #[case::listed("D = {'b': 1, 'a': 2}\nx = list(D)\n")]
    #[case::listed_in_all("__all__ = ['D']\nD = {'b': 1, 'a': 2}\n")]
    #[case::method_len("D = {'b': 1, 'a': 2}\nx = obj.len(D)\n")]
    #[case::nested("D = {'k': {'b': 1, 'a': 2}}\nx = D['k']\n")]
    #[case::nonlocal_rebound(
        "def f():\n    D = {'b': 1, 'a': 2}\n\n    def g():\n        nonlocal D\n        D = {}\n"
    )]
    #[case::passed("D = {'b': 1, 'a': 2}\nf(D)\n")]
    #[case::popped("D = {'b': 1, 'a': 2}\nx = D.popitem()\n")]
    #[case::rebound("D = {'b': 1, 'a': 2}\nD = {}\n")]
    #[case::returned("def f():\n    D = {'b': 1, 'a': 2}\n    return D\n")]
    #[case::reversed("D = {'b': 1, 'a': 2}\nx = reversed(D)\n")]
    #[case::sorted_beside_another("D = {'b': 1, 'a': 2}\nx = sorted(xs, D)\n")]
    #[case::sorted_items("D = {'b': 1, 'a': 2}\nx = sorted(D.items())\n")]
    #[case::sorted_under_a_star_import("from m import *\nD = {'b': 1, 'a': 2}\nx = sorted(D)\n")]
    #[case::starred("D = {'b': 1, 'a': 2}\nx = [*D]\n")]
    #[case::subscript_key("D = {'b': 1, 'a': 2}\nx = E[D]\n")]
    #[case::tupled("D = {'b': 1, 'a': 2}\nx = tuple(D)\n")]
    #[case::unpacked("D = {'b': 1, 'a': 2}\nx = {**D}\n")]
    #[case::unreadable_all("__all__ = names()\nD = {'b': 1, 'a': 2}\n")]
    #[case::values("D = {'b': 1, 'a': 2}\nx = D.values()\n")]
    #[case::walrus("if (D := {'b': 1, 'a': 2}):\n    x = D['a']\n")]
    #[case::yielded("def f():\n    D = {'b': 1, 'a': 2}\n    yield D\n")]
    fn lookup_dicts_keeps_a_dict_any_other_use_reads(#[case] src: &str) {
        let source = parse(src);
        let dict = at(source.text(), "{'b': 1, 'a': 2}");
        assert!(!lookup_dicts(&source).contains(&dict));
    }
}
