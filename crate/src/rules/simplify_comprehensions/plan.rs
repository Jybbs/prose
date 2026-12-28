//! Reads an expression into the rewrite it earns.

use ruff_python_ast::{
    Comprehension, Expr, ExprCall, ExprGenerator, ExprListComp, ExprSetComp, ExprTuple, Keyword,
};

use super::constructor::Constructor;
use crate::primitives::binding::sequence_elts;

/// The rewrite an expression earns, each variant naming what stands in
/// place of the source it covers.
pub(super) enum Plan<'a> {
    /// `ctor(iter)`, the form a copying comprehension settles at.
    Collapse { ctor: Constructor, iter: &'a Expr },
    /// Fixed text standing in for the whole expression.
    Fixed(&'static str),
    /// `dict(a=1)` read as the keywords it carries.
    Keywords(&'a [Keyword]),
    /// A dict built from `inner`'s two-element members.
    Pairs {
        inner: &'a Expr,
        pairs: Vec<&'a ExprTuple>,
    },
    /// `inner` rewrapped in `ctor`'s own delimiters.
    Rewrap { ctor: Constructor, inner: &'a Expr },
}

/// The rewrite `expr` earns, or `None` where it stands as written.
/// `rebound` names the constructors the module binds itself, each of
/// which no longer reaches the builtin.
pub(super) fn plan_for<'a>(expr: &'a Expr, rebound: &[Constructor]) -> Option<Plan<'a>> {
    match expr {
        Expr::Call(call) => call_plan(call, rebound),
        Expr::DictComp(comp) => bare_plan(
            Constructor::Dict,
            rebound,
            &comp.generators,
            &[comp.key.as_deref()?, &comp.value],
        ),
        Expr::ListComp(comp) => {
            bare_plan(Constructor::List, rebound, &comp.generators, &[&comp.elt])
        }
        Expr::SetComp(comp) => bare_plan(Constructor::Set, rebound, &comp.generators, &[&comp.elt]),
        _ => None,
    }
}

/// The rewrite a single-argument constructor call earns, `None` where
/// building `ctor` straight from `arg`'s clauses could raise a different
/// exception.
fn argument_plan<'a>(
    ctor: Constructor,
    rebound: &[Constructor],
    arg: &'a Expr,
) -> Option<Plan<'a>> {
    if !raises_alike(ctor, rebound, arg) {
        return None;
    }
    match ctor {
        Constructor::Dict => dict_plan(rebound, arg),
        Constructor::List => list_plan(rebound, arg),
        Constructor::Set => set_plan(rebound, arg),
        Constructor::Tuple => tuple_plan(arg),
    }
}

/// The rewrite a bare comprehension earns, `None` where the module
/// binds the constructor its collapse would name.
fn bare_plan<'a>(
    ctor: Constructor,
    rebound: &[Constructor],
    generators: &'a [Comprehension],
    elements: &[&'a Expr],
) -> Option<Plan<'a>> {
    if rebound.contains(&ctor) {
        return None;
    }
    comprehension_plan(ctor, rebound, None, generators, elements)
}

/// True where `arg` raises the same exception at the same point once
/// `ctor`'s own comprehension replaces it. Binding a plain name runs no
/// code, so it passes in every form, whereas any other target can raise
/// while it unpacks a member or runs a setter:
///
/// - A list binds every member before `set()` or `dict()` hashes the
///   first, and a set or dict comprehension hashes each member before it
///   binds the next.
/// - A generator turns a `StopIteration` raised inside it into a
///   `RuntimeError`, and a comprehension does not. Unpacking a member
///   written as a list or a tuple into plain names never raises one, and
///   a generator of pairs passes only per [`runs_only_its_iterable`].
fn raises_alike(ctor: Constructor, rebound: &[Constructor], arg: &Expr) -> bool {
    let plain = |generator: &Comprehension| generator.target.is_name_expr();
    match arg {
        Expr::Generator(comp) => {
            comp.generators.iter().all(|generator| {
                plain(generator)
                    || (sequence_elts(&generator.target)
                        .is_some_and(|targets| targets.iter().all(Expr::is_name_expr))
                        && walks_as_pairs(&generator.iter))
            }) && (sequence_elts(&comp.elt).is_none_or(|members| members.len() != 2)
                || runs_only_its_iterable(comp, rebound))
        }
        Expr::ListComp(comp) => ctor == Constructor::List || comp.generators.iter().all(plain),
        _ => true,
    }
}

/// The rewrite a call earns, read from its callee and argument list.
fn call_plan<'a>(call: &'a ExprCall, rebound: &[Constructor]) -> Option<Plan<'a>> {
    let ctor = constructor_of(call)?;
    if rebound.contains(&ctor) {
        return None;
    }
    match (ctor, &*call.arguments.args, &*call.arguments.keywords) {
        (Constructor::Dict, [], []) => Some(Plan::Fixed("{}")),
        (Constructor::List, [], []) => Some(Plan::Fixed("[]")),
        (Constructor::Tuple, [], []) => Some(Plan::Fixed("()")),
        (Constructor::Dict, [], keywords) if keywords.iter().all(|kw| kw.arg.is_some()) => {
            Some(Plan::Keywords(keywords))
        }
        (_, [arg], []) => argument_plan(ctor, rebound, arg),
        _ => None,
    }
}

/// True when `expr` calls one of the four constructors.
fn calls_constructor(expr: &Expr) -> bool {
    expr.as_call_expr().and_then(constructor_of).is_some()
}

/// The rewrite `ctor(iter)` settles at, folding in one more collapse
/// where `iter` is itself a form the constructor absorbs. `None` where
/// `iter` calls a constructor, leaving the source as written.
fn collapse_plan<'a>(
    ctor: Constructor,
    rebound: &[Constructor],
    iter: &'a Expr,
) -> Option<Plan<'a>> {
    argument_plan(ctor, rebound, iter)
        .or_else(|| (!calls_constructor(iter)).then_some(Plan::Collapse { ctor, iter }))
}

/// The rewrite a comprehension over `elements` earns, collapsing where
/// it copies its input and rewrapping `wrapper` where it does not. A
/// bare comprehension carries no wrapper and yields nothing.
fn comprehension_plan<'a>(
    ctor: Constructor,
    rebound: &[Constructor],
    wrapper: Option<&'a Expr>,
    generators: &'a [Comprehension],
    elements: &[&'a Expr],
) -> Option<Plan<'a>> {
    if elements.iter().any(|element| element.is_starred_expr()) {
        return None;
    }
    match copy_iter(ctor, generators, elements) {
        Some(iter) => collapse_plan(ctor, rebound, iter),
        None => wrapper.map(|inner| Plan::Rewrap { ctor, inner }),
    }
}

/// The constructor `call` names, or `None` where it calls anything else.
fn constructor_of(call: &ExprCall) -> Option<Constructor> {
    Constructor::from_name(call.func.as_name_expr()?.id.as_str())
}

/// The iterable a comprehension building `ctor` copies, or `None` where
/// the comprehension filters, transforms, chains, or runs async. A dict
/// built by unpacking pairs copies only an iterable `dict()` walks the
/// same way, per [`walks_as_pairs`], and only under two distinct plain
/// names, per [`may_share_binding`], because a repeated name keeps the
/// second value, a nested target unpacks again, and an attribute target
/// can run a setter.
fn copy_iter<'a>(
    ctor: Constructor,
    generators: &'a [Comprehension],
    elements: &[&Expr],
) -> Option<&'a Expr> {
    let [generator] = generators else {
        return None;
    };
    if generator.is_async || !generator.ifs.is_empty() {
        return None;
    }
    let copies = match (ctor, elements) {
        (Constructor::Dict, [Expr::Name(key), Expr::Name(value)]) => {
            let [Expr::Name(first), Expr::Name(second)] = sequence_elts(&generator.target)? else {
                return None;
            };
            !may_share_binding(&key.id, &value.id)
                && key.id == first.id
                && value.id == second.id
                && walks_as_pairs(&generator.iter)
        }
        (Constructor::List | Constructor::Set, [Expr::Name(element)]) => {
            element.id == generator.target.as_name_expr()?.id
        }
        _ => false,
    };
    copies.then_some(&generator.iter)
}

/// True where `iter` is a list, set, or tuple display, a set
/// comprehension, or a generator, whose every member is itself a list or
/// tuple display. `dict()` copies a mapping's entries whereas a
/// comprehension unpacks each of its keys, and `dict()` reads a member to
/// its end whereas unpacking stops at the third value, which a generator
/// member can tell apart. A list comprehension is absent, because
/// [`pair_comprehension_plan`] would fold it on into a dict
/// comprehension.
fn walks_as_pairs(iter: &Expr) -> bool {
    let displayed = |member: &Expr| sequence_elts(member).is_some();
    match iter {
        Expr::Generator(ExprGenerator { elt, .. }) | Expr::SetComp(ExprSetComp { elt, .. }) => {
            displayed(elt)
        }
        Expr::Set(set) => set.iter().all(displayed),
        _ => sequence_elts(iter).is_some_and(|members| members.iter().all(displayed)),
    }
}

/// The rewrite `dict`'s sole argument earns.
fn dict_plan<'a>(rebound: &[Constructor], arg: &'a Expr) -> Option<Plan<'a>> {
    match arg {
        Expr::Dict(_) => Some(Plan::Rewrap {
            ctor: Constructor::Dict,
            inner: arg,
        }),
        Expr::DictComp(comp) => comprehension_plan(
            Constructor::Dict,
            rebound,
            Some(arg),
            &comp.generators,
            &[comp.key.as_deref()?, &comp.value],
        ),
        Expr::Generator(ExprGenerator {
            elt, generators, ..
        })
        | Expr::ListComp(ExprListComp {
            elt, generators, ..
        }) => pair_comprehension_plan(rebound, arg, generators, elt),
        _ => {
            let pairs = sequence_elts(arg)?
                .iter()
                .map(pair)
                .collect::<Option<Vec<_>>>()?;
            Some(Plan::Pairs { inner: arg, pairs })
        }
    }
}

/// True where evaluating `expr` runs no code of any object it reads,
/// which holds for a name, a literal, a list or tuple of those, and a
/// dict of those under literal keys, because hashing any other key can
/// run a `__hash__`. A constructor call reads as the form it is
/// rewritten to, which settles a nested rewrite in the same pass.
fn inert(expr: &Expr, rebound: &[Constructor]) -> bool {
    match expr {
        Expr::Call(call) => match call_plan(call, rebound) {
            Some(Plan::Fixed(_)) => true,
            Some(Plan::Keywords(keywords)) => keywords
                .iter()
                .all(|keyword| inert(&keyword.value, rebound)),
            Some(Plan::Pairs { inner, pairs }) => {
                sequence_elts(inner).is_some()
                    && pairs
                        .iter()
                        .all(|pair| pair.elts[0].is_literal_expr() && inert(&pair.elts[1], rebound))
            }
            Some(Plan::Rewrap { ctor, inner }) => ctor != Constructor::Set && inert(inner, rebound),
            Some(Plan::Collapse { .. }) => false,
            None => {
                call.arguments.is_empty()
                    && constructor_of(call).is_some_and(|ctor| !rebound.contains(&ctor))
            }
        },
        Expr::Dict(dict) => dict.items.iter().all(|item| {
            item.key.as_ref().is_some_and(Expr::is_literal_expr) && inert(&item.value, rebound)
        }),
        Expr::List(_) | Expr::Tuple(_) => sequence_elts(expr)
            .is_some_and(|members| members.iter().all(|member| inert(member, rebound))),
        _ => expr.is_name_expr() || expr.is_literal_expr(),
    }
}

/// The rewrite `list`'s sole argument earns.
fn list_plan<'a>(rebound: &[Constructor], arg: &'a Expr) -> Option<Plan<'a>> {
    match arg {
        Expr::Generator(ExprGenerator {
            elt, generators, ..
        })
        | Expr::ListComp(ExprListComp {
            elt, generators, ..
        }) => comprehension_plan(Constructor::List, rebound, Some(arg), generators, &[elt]),
        Expr::List(_) | Expr::Tuple(_) => Some(Plan::Rewrap {
            ctor: Constructor::List,
            inner: arg,
        }),
        _ => None,
    }
}

/// True where `first` and `second` are one name, or name one variable
/// inside some class body, where Python reads a private `__k` as `_C__k`
/// for a class `C`. A name ending in two underscores is never private.
fn may_share_binding(first: &str, second: &str) -> bool {
    let mangles_to = |private: &str, other: &str| {
        private.starts_with("__")
            && !private.ends_with("__")
            && other
                .strip_suffix(private)
                .and_then(|prefix| prefix.strip_prefix('_'))
                .is_some_and(|class| !class.is_empty() && !class.starts_with('_'))
    };
    first == second || mangles_to(first, second) || mangles_to(second, first)
}

/// `expr` read as a two-element tuple carrying no starred member, the
/// shape one dict entry is built from.
fn pair(expr: &Expr) -> Option<&ExprTuple> {
    expr.as_tuple_expr()
        .filter(|tuple| tuple.len() == 2 && !tuple.iter().any(Expr::is_starred_expr))
}

/// The rewrite a pair-yielding comprehension earns as `dict`'s argument.
fn pair_comprehension_plan<'a>(
    rebound: &[Constructor],
    inner: &'a Expr,
    generators: &'a [Comprehension],
    elt: &'a Expr,
) -> Option<Plan<'a>> {
    let pair = pair(elt)?;
    let [key, value] = &pair.elts[..] else {
        return None;
    };
    match copy_iter(Constructor::Dict, generators, &[key, value]) {
        Some(iter) => collapse_plan(Constructor::Dict, rebound, iter),
        None => Some(Plan::Pairs {
            inner,
            pairs: vec![pair],
        }),
    }
}

/// True where `comp` runs code only to walk its one iterable, which is
/// evaluated outside the generator, leaving nothing inside it that can
/// raise `StopIteration`. An `async` clause awaits, a filter runs a
/// `__bool__`, and a second clause runs an `__iter__`, so none passes.
fn runs_only_its_iterable(comp: &ExprGenerator, rebound: &[Constructor]) -> bool {
    matches!(&comp.generators[..], [clause] if !clause.is_async && clause.ifs.is_empty())
        && inert(&comp.elt, rebound)
}

/// The rewrite `set`'s sole argument earns. An empty sequence reaches
/// `set()` rather than a brace form, because `{}` names an empty dict.
fn set_plan<'a>(rebound: &[Constructor], arg: &'a Expr) -> Option<Plan<'a>> {
    match arg {
        Expr::Generator(ExprGenerator {
            elt, generators, ..
        })
        | Expr::ListComp(ExprListComp {
            elt, generators, ..
        })
        | Expr::SetComp(ExprSetComp {
            elt, generators, ..
        }) => comprehension_plan(Constructor::Set, rebound, Some(arg), generators, &[elt]),
        Expr::List(_) | Expr::Set(_) | Expr::Tuple(_) => match sequence_elts(arg) {
            Some([]) => Some(Plan::Fixed("set()")),
            _ => Some(Plan::Rewrap {
                ctor: Constructor::Set,
                inner: arg,
            }),
        },
        _ => None,
    }
}

/// The rewrite `tuple`'s sole argument earns. A comprehension is absent
/// here, because Python spells no tuple comprehension.
fn tuple_plan(arg: &Expr) -> Option<Plan<'_>> {
    matches!(arg, Expr::List(_) | Expr::Tuple(_)).then_some(Plan::Rewrap {
        ctor: Constructor::Tuple,
        inner: arg,
    })
}
