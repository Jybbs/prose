//! The colon-context walk: the [`ColonEmitter`] contract every `:`
//! rule implements and the visitor that drives it across a module.
//! `contexts` builds the alignment member for each context and
//! `columns` settles the two columns a docstring entry run carries,
//! reaching every docstring through the shared `walk_docstrings`.

use ruff_python_ast::{
    Expr, Parameters, Stmt,
    visitor::{Visitor as AstVisitor, walk_expr, walk_parameters},
};
use ruff_text_size::{Ranged, TextRange};

use crate::{
    primitives::{aligner, padding::Stranding, range::overlaps, walk::walk_stmt},
    rules::RuleId,
    source::Source,
};

mod columns;
mod contexts;

pub(crate) use columns::EntryColumns;
use columns::docstring_runs_within;
pub(crate) use contexts::{annotated_assignment_groups, dict_entry_slot, match_case};
use contexts::{dict_member_groups, match_case_members, parameter_groups};

/// Receiver for the colon-context walker. `handle` is the catch-all
/// for annotated assignments, dict entries, and parameters, with
/// `dict_entries` and `match_arms` defaulting to it so a rule can
/// override either. `dict_entries` also names the dict spanning the
/// run. `docstring_entries` carries both of a run's columns and
/// defaults to the `:` rows alone, leaving the type-group column to a
/// rule that overrides it. `rule` names the consuming rule so the group
/// builders can hold its skip-suppressed rows out of alignment. Call
/// `walk` to drive the emitter across `source`.
pub(crate) trait ColonEmitter {
    fn dict_entries(&mut self, _dict: TextRange, members: &[aligner::Member]) {
        self.handle(members);
    }

    fn docstring_entries(&mut self, run: &EntryColumns) {
        self.handle(run.colons());
    }

    fn handle(&mut self, members: &[aligner::Member]);

    fn match_arms(&mut self, members: &[aligner::Member]) {
        self.handle(members);
    }

    fn rule(&self) -> RuleId;

    fn stranding(&self) -> Stranding;

    /// False where the caller reads code contexts alone and skips
    /// docstring entry runs.
    fn walks_docstrings(&self) -> bool {
        true
    }

    /// Drives `self` across every `:` context in `source`'s module
    /// body, recursing into nested classes, functions, matches, and
    /// expressions.
    fn walk(&mut self, source: &Source)
    where
        Self: Sized,
    {
        self.walk_within(source, &[source.module_range()]);
    }

    /// Drives `self` across every `:` context a statement reaching one
    /// of `windows` holds. Each body forms its groups across all of its
    /// siblings, and the walk descends only into the statements a
    /// window reaches, so a context outside every window is visited
    /// only where its group straddles one.
    fn walk_within(&mut self, source: &Source, windows: &[TextRange])
    where
        Self: Sized,
    {
        if self.walks_docstrings() {
            for run in &docstring_runs_within(source, windows, self.stranding()) {
                self.docstring_entries(run);
            }
        }
        let mut visitor = ContextVisitor {
            emitter: self,
            source,
            windows,
        };
        visitor.visit_body(&source.ast().body);
    }
}

struct ContextVisitor<'a, E> {
    emitter: &'a mut E,
    source: &'a Source,
    windows: &'a [TextRange],
}

impl<'a, E: ColonEmitter> AstVisitor<'a> for ContextVisitor<'a, E> {
    fn visit_body(&mut self, body: &'a [Stmt]) {
        if body.iter().any(Stmt::is_ann_assign_stmt) {
            for group in annotated_assignment_groups(
                self.source,
                self.emitter.rule(),
                self.source.adjacent_rows(body),
                self.emitter.stranding(),
                |_| false,
            ) {
                self.emitter.handle(&group);
            }
        }
        for stmt in body {
            if overlaps(stmt.range(), self.windows) {
                self.visit_stmt(stmt);
            }
        }
    }

    fn visit_expr(&mut self, expr: &'a Expr) {
        if let Expr::Dict(d) = expr
            && !d.items.is_empty()
        {
            for group in dict_member_groups(
                self.source,
                self.emitter.rule(),
                d,
                self.emitter.stranding(),
            ) {
                self.emitter.dict_entries(d.range(), &group);
            }
        }
        walk_expr(self, expr);
    }

    fn visit_parameters(&mut self, parameters: &'a Parameters) {
        if parameters.iter().any(|param| param.annotation().is_some()) {
            for group in parameter_groups(
                self.source,
                self.emitter.rule(),
                parameters,
                self.emitter.stranding(),
            ) {
                self.emitter.handle(&group);
            }
        }
        walk_parameters(self, parameters);
    }

    fn visit_stmt(&mut self, stmt: &'a Stmt) {
        if let Stmt::Match(m) = stmt {
            self.emitter.match_arms(&match_case_members(
                self.source,
                &m.cases,
                self.emitter.stranding(),
            ));
        }
        walk_stmt(self, stmt);
    }
}
