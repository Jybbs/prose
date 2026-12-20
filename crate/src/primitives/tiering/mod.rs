//! Topological tiering of definition runs by evaluation-time
//! dependency, alongside the soundness check a reorder runs against
//! that same reference graph and the fence a class raises where its
//! base list runs a hook no static read of the module follows.

use std::cell::OnceCell;

use itertools::Itertools;
use ruff_python_ast::Stmt;
use ruff_text_size::{Ranged, TextSize};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::source::Source;

mod annotations;
mod fences;
mod reach;
mod refs;
mod runs;
mod strands;
mod tiers;

pub(crate) use annotations::Annotations;
pub(crate) use fences::fenced_slots;
pub(crate) use reach::{CallReach, call_reachable};
use reach::{called_names, calls_any_in};
use refs::eval_time_refs;
pub(crate) use refs::{eval_refs, observed_refs, type_alias_values, walk_lambda_defaults};
pub(crate) use runs::{DefRun, def_run_tier_keys};
pub(crate) use strands::Strands;
pub(crate) use tiers::tier_levels;

/// The evaluation-time references and the evaluated names of a body,
/// the pair an [`Evaluation`] borrows. Non-member references and
/// call-graph widening are deferred until [`Evaluation::names`] is
/// actually read by a soundness check.
pub(crate) struct Evaluated<'src> {
    annotations: Annotations,
    body: &'src [Stmt],
    defined: FxHashSet<&'src str>,
    names: OnceCell<Option<FxHashMap<TextSize, Vec<&'src str>>>>,
    refs: FxHashMap<TextSize, Vec<&'src str>>,
    source: &'src Source,
}

impl<'src> Evaluated<'src> {
    /// The pair over `body`, precomputing evaluation-time references
    /// only for statements matching `eager` and deferring remaining
    /// statement references, call-graph widening, and `type` alias
    /// expansion until [`Evaluation::names`] is actually read.
    pub(crate) fn lazy(
        source: &'src Source,
        body: &'src [Stmt],
        defined: FxHashSet<&'src str>,
        annotations: Annotations,
        eager: impl Fn(&Stmt) -> bool,
    ) -> Self {
        let refs = eval_time_refs_matching(body, annotations, eager);
        Self {
            annotations,
            body,
            defined,
            names: OnceCell::new(),
            refs,
            source,
        }
    }

    pub(crate) fn evaluation(&self) -> Evaluation<'_, 'src> {
        Evaluation { evaluated: self }
    }

    fn names_map(&self) -> &FxHashMap<TextSize, Vec<&'src str>> {
        self.names
            .get_or_init(|| {
                let reachable = if consults_call_graph(self.body, &self.refs, &self.defined) {
                    call_reachable(self.source.binding_analysis(), self.body)
                } else {
                    CallReach::default()
                };
                let has_aliases = self.body.iter().any(Stmt::is_type_alias_stmt);
                let mut all_refs: Option<FxHashMap<TextSize, Vec<&'src str>>> = None;
                for stmt in self.body {
                    if !self.refs.contains_key(&stmt.start()) {
                        let mut extra = eval_time_refs(stmt, self.annotations);
                        if !extra.is_empty() {
                            if extra.len() > 1 {
                                extra.sort_unstable();
                                extra.dedup();
                            }
                            all_refs
                                .get_or_insert_with(|| self.refs.clone())
                                .insert(stmt.start(), extra);
                        }
                    }
                }
                if !reachable.is_empty() || has_aliases {
                    let base = all_refs.as_ref().unwrap_or(&self.refs);
                    Some(evaluated_names_of(self.body, &reachable, base))
                } else {
                    all_refs
                }
            })
            .as_ref()
            .unwrap_or(&self.refs)
    }
}

/// What evaluating a statement reads, being the module-scope names it
/// evaluates and the evaluation-time references of every statement in
/// the body, each keyed by start offset.
#[derive(Clone, Copy)]
pub(crate) struct Evaluation<'a, 'src> {
    evaluated: &'a Evaluated<'src>,
}

impl<'a, 'src> Evaluation<'a, 'src> {
    /// Every module-scope name evaluating `stmt` reads, empty for a
    /// statement outside the body the cache was built over.
    fn names(self, stmt: &Stmt) -> &'a [&'src str] {
        lookup(self.evaluated.names_map(), stmt)
    }

    /// The evaluation-time references of `stmt`, empty for a statement
    /// outside the body the cache was built over.
    fn refs_of(self, stmt: &Stmt) -> &'a [&'src str] {
        lookup(&self.evaluated.refs, stmt)
    }
}

/// The names `map` holds for `stmt`, empty for a statement outside the
/// body the map was built over.
fn lookup<'a, 'src>(map: &'a FxHashMap<TextSize, Vec<&'src str>>, stmt: &Stmt) -> &'a [&'src str] {
    map.get(&stmt.start()).map_or(&[], Vec::as_slice)
}

/// True where some statement of `body` reaches another definition's body
/// at evaluation time. A non-definition reaches one by calling a name
/// `defined` binds, and a definition reaches one where its own
/// evaluation surface, a base list or a decorator or a default, names a
/// sibling definition, read off the `refs` map.
pub(crate) fn consults_call_graph(
    body: &[Stmt],
    refs: &FxHashMap<TextSize, Vec<&str>>,
    defined: &FxHashSet<&str>,
) -> bool {
    if defined.is_empty() {
        return false;
    }
    body.iter().any(|stmt| match stmt {
        Stmt::FunctionDef(_) | Stmt::ClassDef(_) => refs
            .get(&stmt.start())
            .is_some_and(|names| names.iter().any(|name| defined.contains(name))),
        _ => calls_any_in(stmt, defined),
    })
}

/// Every name a module-level definition of `body` binds.
pub(crate) fn definition_names(body: &[Stmt]) -> FxHashSet<&str> {
    body.iter().filter_map(definition_name).collect()
}

/// The evaluation-time references of every statement in `body`, keyed
/// by start offset, each list holding a name once and statements with
/// no references left out.
pub(crate) fn eval_time_refs_of(
    body: &[Stmt],
    annotations: Annotations,
) -> FxHashMap<TextSize, Vec<&str>> {
    eval_time_refs_matching(body, annotations, |_| true)
}

/// The evaluation-time references of every statement in `body` matching
/// `include`, keyed by start offset, each list holding a name once and
/// empty lists left out.
fn eval_time_refs_matching(
    body: &[Stmt],
    annotations: Annotations,
    include: impl Fn(&Stmt) -> bool,
) -> FxHashMap<TextSize, Vec<&str>> {
    let mut map = FxHashMap::default();
    for stmt in body {
        if !include(stmt) {
            continue;
        }
        let mut refs = eval_time_refs(stmt, annotations);
        if refs.is_empty() {
            continue;
        }
        if refs.len() > 1 {
            refs.sort_unstable();
            refs.dedup();
        }
        map.insert(stmt.start(), refs);
    }
    map
}

/// The name a module-level definition binds, `None` for any other
/// statement.
fn definition_name(stmt: &Stmt) -> Option<&str> {
    match stmt {
        Stmt::ClassDef(class) => Some(class.name.as_str()),
        Stmt::FunctionDef(func) => Some(func.name.as_str()),
        _ => None,
    }
}

/// Every module-scope name evaluating each statement of `body` reads,
/// keyed by start offset: its own evaluation-time references, widened
/// by the reach of every definition those references name where the
/// statement is a definition and by the reach of every definition it
/// calls otherwise. A statement naming a `type` alias of `body` also
/// reads every name that alias's value reads, since reading the alias's
/// `__value__` evaluates that value.
fn evaluated_names_of<'src>(
    body: &'src [Stmt],
    reachable: &CallReach<'src>,
    refs: &FxHashMap<TextSize, Vec<&'src str>>,
) -> FxHashMap<TextSize, Vec<&'src str>> {
    let evaluated: Vec<Vec<&'src str>> = body
        .iter()
        .map(|stmt| {
            let own = lookup(refs, stmt);
            let called;
            let runs: &[&str] = if reachable.is_empty()
                || matches!(stmt, Stmt::FunctionDef(_) | Stmt::ClassDef(_))
            {
                own
            } else {
                called = called_names(stmt);
                &called
            };
            own.iter()
                .copied()
                .chain(
                    runs.iter()
                        .flat_map(|ran| reachable.get(ran))
                        .flatten()
                        .copied(),
                )
                .unique()
                .collect()
        })
        .collect();
    let aliases: FxHashMap<&str, &[&str]> = body
        .iter()
        .zip(&evaluated)
        .filter_map(|(stmt, names)| {
            let alias = stmt.as_type_alias_stmt()?;
            Some((alias.name.as_name_expr()?.id.as_str(), names.as_slice()))
        })
        .collect();
    body.iter()
        .zip(&evaluated)
        .map(|(stmt, names)| {
            let through = names
                .iter()
                .filter_map(|name| aliases.get(name).copied())
                .flatten();
            (
                stmt.start(),
                names.iter().chain(through).copied().unique().collect(),
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use indoc::indoc;
    use rstest::rstest;

    use super::*;
    use crate::testing::parse;

    #[rstest]
    #[case::no_definitions("print(1)\n", false)]
    #[case::external_call_only("def alpha():\n    pass\n\nprint(1)\n", false)]
    #[case::local_call("def alpha():\n    pass\n\nalpha()\n", true)]
    fn consults_call_graph_narrows_to_locally_defined_names(
        #[case] src: &str,
        #[case] expected: bool,
    ) {
        let source = parse(src);
        let body = &source.ast().body;
        let refs = eval_time_refs_of(body, Annotations::Eager);
        let defined = definition_names(body);
        assert_eq!(consults_call_graph(body, &refs, &defined), expected);
    }

    #[test]
    fn lazy_evaluation_backfills_non_member_refs_when_names_are_read() {
        let source = parse(indoc! {"
            def alpha():
                pass

            VALUE = alpha
        "});
        let body = &source.ast().body;
        let evaluated = Evaluated::lazy(
            &source,
            body,
            definition_names(body),
            Annotations::Eager,
            |stmt| matches!(stmt, Stmt::ClassDef(_) | Stmt::FunctionDef(_)),
        );
        let eval = evaluated.evaluation();
        assert!(eval.refs_of(&body[1]).is_empty());
        assert_eq!(eval.names(&body[1]), &["alpha"]);
    }
}
