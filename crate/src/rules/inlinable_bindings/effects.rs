//! The points of a function body that run code, delete a name, or
//! store one, in the order Python evaluates them, which an inline
//! moving a value past them would reorder.

use std::cmp::Reverse;

use ruff_python_ast::{
    Expr, ExprAttribute, ExprContext, ExprSubscript, Stmt, WithItem,
    visitor::{Visitor, walk_expr, walk_with_item},
};
use ruff_text_size::{Ranged, TextRange, TextSize};
use rustc_hash::FxHashMap;
use smallvec::SmallVec;

use super::BindingAnalysis;

use crate::primitives::{
    effect::runs_code, range::blocks_span, scope::sub_bodies, slots::starting_within,
    tiering::walk_lambda_defaults, walk::walk_stmt,
};

/// Nested syntax ranges, linked to their immediate parents so a query
/// visits only the enclosing statements or branches after one search.
#[derive(Default)]
pub(super) struct Regions<T> {
    entries: Vec<(TextRange, T, Option<usize>)>,
}

impl<T> Regions<T> {
    fn push(&mut self, range: TextRange, item: T) {
        self.entries.push((range, item, None));
    }

    fn index(&mut self) {
        self.entries
            .sort_unstable_by_key(|(range, ..)| (range.start(), Reverse(range.end())));
        let mut parents: Vec<usize> = Vec::new();
        for i in 0..self.entries.len() {
            let range = self.entries[i].0;
            while parents
                .last()
                .is_some_and(|&p| !self.entries[p].0.contains_range(range))
            {
                parents.pop();
            }
            self.entries[i].2 = parents.last().copied();
            parents.push(i);
        }
    }

    fn enclosing(&self, at: TextSize) -> impl Iterator<Item = &(TextRange, T, Option<usize>)> {
        let end = self
            .entries
            .partition_point(|(range, ..)| range.start() <= at);
        std::iter::successors(end.checked_sub(1), |&i| self.entries[i].2)
            .map(|i| &self.entries[i])
            .filter(move |(range, ..)| range.contains(at))
    }

    pub(super) fn innermost(&self, at: TextSize) -> Option<TextRange> {
        self.enclosing(at).next().map(|entry| entry.0)
    }
}

impl From<Vec<TextRange>> for Regions<()> {
    fn from(ranges: Vec<TextRange>) -> Self {
        let mut regions = Self::default();
        for range in ranges {
            regions.push(range, ());
        }
        regions.index();
        regions
    }
}

/// Source order indexes the names inside a value. Evaluation order
/// indexes the intervening effects, including a store after its RHS.
#[derive(Default)]
pub(super) struct Effects<'src> {
    arms: Regions<Vec<TextRange>>,
    names: Vec<(TextSize, usize, Option<&'src str>)>,
    reads: Vec<(TextSize, usize)>,
    writes: Vec<Writes>,
    runs: Vec<Action>,
    deletes: FxHashMap<&'src str, Vec<Action>>,
    order: usize,
    statements: Regions<()>,
}

/// A function or class definition, for example, binds a name without
/// visiting a store expression. Such writes use source order alone.
#[derive(Default)]
struct Writes {
    ordered: SmallVec<[Action; 1]>,
    other: Vec<TextSize>,
}

struct Action {
    order: usize,
    range: TextRange,
    // Monotone bounds for a literal value or a deferred read, where
    // one end of the query uses source order instead of evaluation order.
    latest_start: TextSize,
    earliest_end: TextSize,
}

impl Action {
    fn new(range: TextRange, order: usize) -> Self {
        Self {
            range,
            order,
            latest_start: range.start(),
            earliest_end: range.end(),
        }
    }

    fn index(actions: &mut [Self]) {
        let mut start = TextSize::default();
        for action in actions.iter_mut() {
            start = start.max(action.range.start());
            action.latest_start = start;
        }
        let mut end = TextSize::new(u32::MAX);
        for action in actions.iter_mut().rev() {
            end = end.min(action.range.end());
            action.earliest_end = end;
        }
    }
}

impl<'src> Effects<'src> {
    pub(super) fn read(scope: &'src Stmt, analysis: &BindingAnalysis) -> Self {
        let mut effects = Self::default();
        let Stmt::FunctionDef(function) = scope else {
            return effects;
        };
        effects.visit_body(&function.body);
        effects
            .names
            .sort_unstable_by_key(|&(at, order, _)| (at, order));
        effects.statements.index();
        effects.arms.index();
        for actions in effects.deletes.values_mut().chain([&mut effects.runs]) {
            Action::index(actions);
        }
        for id in analysis.bindings_in_scope(scope) {
            let reads = analysis.read_offsets(id);
            if reads.is_empty() {
                continue;
            }
            let mut writes = Writes::default();
            for &at in analysis.write_offsets(id) {
                if let Some(order) = effects.position(at) {
                    writes
                        .ordered
                        .push(Action::new(TextRange::empty(at), order));
                } else {
                    writes.other.push(at);
                }
            }
            writes.ordered.sort_unstable_by_key(|action| action.order);
            Action::index(&mut writes.ordered);
            writes.other.sort_unstable();
            let index = effects.writes.len();
            effects.writes.push(writes);
            effects.reads.extend(reads.iter().map(|&at| (at, index)));
        }
        effects.reads.sort_unstable_by_key(|read| read.0);
        effects
    }

    fn action(&mut self, range: TextRange, deleted: Option<&'src str>) {
        let actions = match deleted {
            Some(name) => self.deletes.entry(name).or_default(),
            None => &mut self.runs,
        };
        actions.push(Action::new(range, self.order));
        self.order += 1;
    }

    fn any_reachable<T>(
        &self,
        value: TextRange,
        read: TextSize,
        mut points: &[T],
        mut range: impl FnMut(&T) -> TextRange,
        ahead: impl Fn(&T) -> bool,
    ) -> bool {
        while let Some((point, rest)) = points.split_first() {
            points = rest;
            if !ahead(point) {
                continue;
            }
            let Some(arm) = self.excluded_arm(value, read, range(point)) else {
                return true;
            };
            // Each arm is visited as a unit. Even in evaluation order,
            // its remaining effects form one prefix of the slice.
            let end = rest.partition_point(|next| arm.contains_range(range(next)));
            points = &rest[end..];
        }
        false
    }

    fn excluded_arm(&self, value: TextRange, read: TextSize, at: TextRange) -> Option<TextRange> {
        self.arms.enclosing(read).find_map(|(_, arms, _)| {
            let containing = |range: TextRange| {
                let i = arms.partition_point(|arm| arm.end() < range.end());
                arms.get(i).filter(|arm| arm.contains_range(range))
            };
            if read >= arms.last()?.end() || containing(value).is_some() {
                return None;
            }
            containing(at).filter(|arm| arm.end() <= read).copied()
        })
    }

    fn position(&self, at: TextSize) -> Option<usize> {
        let i = self.names.partition_point(|name| name.0 < at);
        self.names
            .get(i)
            .filter(|name| name.0 == at)
            .map(|name| name.1)
    }

    /// Returns `true` when a point running after `value` and before
    /// `read`, on the path reaching `read`, runs code, deletes a name
    /// `value` reads, or rebinds one of the
    /// names `value` reads. A read inside a nested function or lambda
    /// body counts the points ending before the statement holding it.
    pub(super) fn between(&self, value: TextRange, read: TextSize) -> bool {
        let reached = self.position(read);
        let names = || starting_within(&self.names, value, |name| name.0);
        let settled = names().map(|name| name.1).max();
        let statement = self
            .statements
            .innermost(read)
            .map_or(read, |range| range.start());
        let ahead = |order: Option<usize>, at: TextRange| {
            !at.contains(read)
                && match order.zip(settled) {
                    Some((order, settled)) => order > settled && !value.contains_range(at),
                    None => at.start() >= value.end(),
                }
                && match order.zip(reached) {
                    Some((order, reached)) => order < reached,
                    None => at.end() <= statement,
                }
        };
        let intervenes = |actions: &[Action]| {
            let start = actions.partition_point(|action| {
                settled.map_or(action.latest_start < value.end(), |order| {
                    action.order <= order
                })
            });
            let end = actions.partition_point(|action| {
                reached.map_or(action.earliest_end <= statement, |order| {
                    action.order < order
                })
            });
            self.any_reachable(
                value,
                read,
                &actions[start.min(end)..end],
                |action| action.range,
                |action| ahead(Some(action.order), action.range),
            )
        };
        intervenes(&self.runs)
            || starting_within(&self.reads, value, |read| read.0).any(|&(_, index)| {
                let writes = &self.writes[index];
                let start = writes.other.partition_point(|&write| write < value.end());
                let end = writes.other.partition_point(|&write| write <= statement);
                intervenes(&writes.ordered)
                    || self.any_reachable(
                        value,
                        read,
                        &writes.other[start.min(end)..end],
                        |&write| TextRange::empty(write),
                        |_| true,
                    )
            })
            || (!self.deletes.is_empty()
                && names()
                    .filter_map(|name| self.deletes.get(name.2?))
                    .any(|actions| intervenes(actions)))
    }
}

impl<'src> Visitor<'src> for Effects<'src> {
    fn visit_expr(&mut self, expr: &'src Expr) {
        match expr {
            Expr::Attribute(ExprAttribute { ctx, .. })
            | Expr::Subscript(ExprSubscript { ctx, .. })
                if !ctx.is_load() =>
            {
                self.action(expr.range(), None);
            }
            Expr::If(node) => self
                .arms
                .push(node.range, vec![node.body.range(), node.orelse.range()]),
            Expr::Lambda(lambda) => {
                walk_lambda_defaults(self, lambda);
                return;
            }
            Expr::Name(name) if name.ctx.is_del() => {
                self.action(name.range, Some(name.id.as_str()))
            }
            Expr::Name(name) => {
                let loaded = (name.ctx == ExprContext::Load).then_some(name.id.as_str());
                self.names.push((name.start(), self.order, loaded));
                self.order += 1;
            }
            _ if runs_code(expr) => self.action(expr.range(), None),
            _ => {}
        }
        walk_expr(self, expr);
    }

    fn visit_stmt(&mut self, stmt: &'src Stmt) {
        self.statements.push(stmt.range(), ());
        match stmt {
            Stmt::AugAssign(node) if !node.target.is_name_expr() => {
                self.visit_expr(&node.target);
                self.visit_expr(&node.value);
                return;
            }
            Stmt::For(node) if node.is_async => self.action(node.iter.range(), None),
            Stmt::FunctionDef(node) => {
                for decorator in &node.decorator_list {
                    self.visit_expr(&decorator.expression);
                }
                for default in node
                    .parameters
                    .iter_non_variadic_params()
                    .filter_map(|parameter| parameter.default())
                {
                    self.visit_expr(default);
                }
                return;
            }
            Stmt::If(_) | Stmt::Match(_) => self.arms.push(
                stmt.range(),
                sub_bodies(stmt)
                    .into_iter()
                    .map(|(body, _)| blocks_span(body))
                    .collect(),
            ),
            Stmt::Import(_) | Stmt::ImportFrom(_) => self.action(stmt.range(), None),
            _ => {}
        }
        walk_stmt(self, stmt);
    }

    fn visit_with_item(&mut self, item: &'src WithItem) {
        self.action(item.range(), None);
        walk_with_item(self, item);
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;
    use crate::testing::parse;

    fn effect_between(src: &str) -> bool {
        let source = parse(src);
        let value = TextRange::at(
            TextSize::try_from(src.find("n.size").expect("each case writes `n.size`"))
                .expect("the offset fits"),
            TextSize::of("n.size"),
        );
        let read = src.rfind('x').expect("the read names `x`");
        Effects::read(&source.ast().body[0], source.binding_analysis())
            .between(value, TextSize::try_from(read).expect("the offset fits"))
    }

    #[rstest]
    #[case::assignment_of_a_literal("y = 1", false)]
    #[case::assignment_of_another_name("y = m", false)]
    #[case::async_for("async for i in xs:\n        pass", true)]
    #[case::attribute_store("n.size = 0", true)]
    #[case::await_expression("await g()", true)]
    #[case::call("g()", true)]
    #[case::class_body_call("class C:\n        y = g()", true)]
    #[case::class_rebinding_a_name_the_value_reads("class n:\n        pass", true)]
    #[case::comprehension("ys = [i for i in m]", true)]
    #[case::delete_of_a_name_the_value_reads("del n", true)]
    #[case::delete_of_another_name("del m", false)]
    #[case::except_rebinding_a_name_the_value_reads(
        "try:\n        pass\n    except E as n:\n        pass",
        true
    )]
    #[case::import("import json", true)]
    #[case::import_from("from os import path", true)]
    #[case::lambda_body_call("h = lambda: g()", false)]
    #[case::lambda_default_call("h = lambda a=g(): a", true)]
    #[case::loop_holding_a_call("for i in xs:\n        g(i)", true)]
    #[case::loop_without_a_call("for i in xs:\n        y = i", false)]
    #[case::match_capture_rebinding_a_name_the_value_reads(
        "match m:\n        case n:\n            pass",
        true
    )]
    #[case::nested_def_body_call("def h():\n        g()", false)]
    #[case::nested_def_decorator_call("@g()\n    def h():\n        pass", true)]
    #[case::nested_def_default_call("def h(a=g()):\n        pass", true)]
    #[case::rebinding_a_name_the_value_reads("n = 1", true)]
    #[case::subscript_delete("del n[0]", true)]
    #[case::with_entry("with m:\n        pass", true)]
    #[case::yield_expression("yield", true)]
    #[case::yield_from("yield from xs", true)]
    fn between_reads_each_statement_shape(#[case] between: &str, #[case] runs: bool) {
        let src = format!("async def f(n, m, xs):\n    x = n.size\n    {between}\n    return x\n");
        assert_eq!(effect_between(&src), runs, "{between}");
    }

    #[test]
    fn between_counts_a_sibling_arm_once_the_write_sits_in_an_arm() {
        assert!(effect_between(
            "def f(n, xs):\n    for i in xs:\n        if i:\n            x = n.size\n        elif i == 1:\n            g()\n        else:\n            return x\n"
        ));
    }

    #[test]
    fn between_reads_a_store_target_ahead_of_the_value() {
        assert!(effect_between(
            "def f(n, d):\n    d[g()] = x = n.size\n    return x\n"
        ));
    }

    #[test]
    fn between_reads_the_header_of_the_block_holding_the_read() {
        assert!(effect_between(
            "def f(n):\n    x = n.size\n    if g():\n        return x\n"
        ));
    }

    #[rstest]
    #[case::elif_test_ahead_of_the_arm(
        "if c:\n        pass\n    elif g():\n        return x",
        true
    )]
    #[case::elif_test_holding_the_read("if c:\n        g()\n    elif x:\n        pass", false)]
    #[case::guard_after_an_excluded_arm(
        "if c:\n        g()\n        h()\n    elif k():\n        return x",
        true
    )]
    #[case::writes_after_an_excluded_arm(
        "if c:\n        n = 1\n        n = 2\n    else:\n        n = 3\n        return x",
        true
    )]
    #[case::deletes_in_an_excluded_arm(
        "if c:\n        del n\n        del n\n    else:\n        return x",
        false
    )]
    #[case::else_beside_a_call("if c:\n        g()\n    else:\n        return x", false)]
    #[case::except_after_a_try_body("try:\n        g()\n    except E:\n        return x", true)]
    #[case::for_else_after_the_loop("for i in xs:\n        g()\n    else:\n        return x", true)]
    #[case::match_case_beside_a_call(
        "match m:\n        case 1:\n            g()\n        case _:\n            return x",
        false
    )]
    #[case::match_guard_ahead_of_the_case(
        "match m:\n        case 1 if g():\n            pass\n        case _:\n            return x",
        true
    )]
    #[case::nested_else_beside_a_call(
        "if c:\n        pass\n    else:\n        if d:\n            g()\n        else:\n            return x",
        false
    )]
    #[case::rebinding_in_a_sibling_arm("if c:\n        n = 1\n    else:\n        return x", false)]
    fn between_skips_the_arms_beside_the_read(#[case] arms: &str, #[case] runs: bool) {
        let src = format!("def f(n, m, xs):\n    x = n.size\n    {arms}\n");
        assert_eq!(effect_between(&src), runs, "{arms}");
    }

    #[test]
    fn an_excluded_arm_takes_logarithmic_range_probes() {
        let calls = "        g()\n".repeat(512);
        let text =
            format!("def f(n):\n    x = n.size\n    if n:\n{calls}    else:\n        return x\n");
        let source = parse(&text);
        let effects = Effects::read(&source.ast().body[0], source.binding_analysis());
        let start = TextSize::try_from(text.find("n.size").expect("value")).expect("offset");
        let value = TextRange::at(start, TextSize::of("n.size"));
        let read = TextSize::try_from(text.rfind('x').expect("read")).expect("offset");
        let mut probes = 0;
        assert_eq!(effects.runs.len(), 512);
        assert!(!effects.any_reachable(
            value,
            read,
            &effects.runs,
            |action| {
                probes += 1;
                action.range
            },
            |_| true,
        ));
        assert!(
            probes <= effects.runs.len().ilog2() + 2,
            "{probes} range probes"
        );
    }

    #[rstest]
    #[case::augmented_rebinding_after_the_read("n += x", false)]
    #[case::augmented_store_after_the_read("d[x] += g()", false)]
    #[case::branch_beside_the_read("return g() if c else x", false)]
    #[case::call_ahead_of_the_read("return g() + x", true)]
    #[case::call_after_the_read("return x + g()", false)]
    #[case::call_argument_ahead_of_the_read("return h(g(), x)", true)]
    #[case::call_holding_the_read("return g(x)", false)]
    #[case::comprehension_holding_its_first_iterable("return [g(i) for i in x]", false)]
    #[case::condition_ahead_of_the_read("return x if g() else 0", true)]
    #[case::conditional_ahead_of_the_read("return (g() if c else 0) + x", true)]
    #[case::short_circuit_ahead_of_the_read("return g() or x", true)]
    #[case::short_circuit_after_the_read("return x or g()", false)]
    #[case::store_value_ahead_of_its_target("d[x] = g()", true)]
    #[case::walrus_rebinding_ahead_of_the_read("return (n := 1) + x", true)]
    #[case::with_item_after_the_read("with open(x), g():\n        pass", false)]
    #[case::with_item_ahead_of_the_read("with g(), open(x):\n        pass", true)]
    fn between_reads_the_read_statement_in_evaluation_order(
        #[case] read: &str,
        #[case] runs: bool,
    ) {
        let src = format!("def f(n, c, d):\n    x = n.size\n    {read}\n");
        assert_eq!(effect_between(&src), runs, "{read}");
    }

    #[test]
    fn effects_outside_each_candidate_and_unrelated_deletes_are_skipped() {
        use std::fmt::Write;
        let mut text = String::from("def f(n):\n");
        for i in 0..512 {
            writeln!(
                text,
                "    g()\n    n = values[{i}]\n    v{i} = n.size\n    del other{i}\n    use(v{i})"
            )
            .expect("source");
        }
        let source = parse(&text);
        let effects = Effects::read(&source.ast().body[0], source.binding_analysis());
        for (i, (start, _)) in text.match_indices("n.size").enumerate() {
            let range = TextRange::at(
                TextSize::try_from(start).expect("start"),
                TextSize::of("n.size"),
            );
            let read = start + text[start..].find(&format!("use(v{i})")).expect("read") + 4;
            assert!(!effects.between(range, TextSize::try_from(read).expect("offset")));
        }
    }

    #[test]
    fn deferred_reads_stop_at_the_innermost_containing_statement() {
        for (before, expected) in [("g()", true), ("pass", false)] {
            let text = format!(
                "def f(n):\n    x = n.size\n    if n:\n        {before}\n        def nested():\n            return x\n        g()\n"
            );
            assert_eq!(effect_between(&text), expected);
        }
    }
}
