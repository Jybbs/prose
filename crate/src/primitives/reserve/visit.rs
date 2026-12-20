//! Walks a module collecting the columns each reserved run settles to.

use ruff_python_ast::{Keyword, Parameters};
use ruff_source_file::LineRanges;

use super::*;
use crate::{
    primitives::{binding::assigned_value, colon_targets, range::overlaps, slots::item_holding},
    rules::align_colons::AlignColons,
};

/// Collects the rule's runs, retaining their source rows for the
/// capped columns that need to measure values.
pub(super) struct ReserveVisitor<'src, 'm> {
    /// The annotated-assignment runs `align-colons` forms over the same
    /// rows as the statement runs, empty where that rule is off.
    pub(super) colons: Vec<Run<'src>>,
    pub(super) measure: &'m Measure<'src, 'm>,
    /// The completion of a carried table, the walk forming a body's
    /// runs over the slices it names and descending into the statements
    /// its windows reach alone, or `None` for a walk over the whole
    /// tree.
    pub(super) reform: Option<&'m Reform>,
    pub(super) rule: RuleId,
    pub(super) runs: Vec<Run<'src>>,
    pub(super) scope: BodyScope,
    /// The owner and row span of each carried run formed over a reorder
    /// rule's seating, empty for a walk over the whole tree.
    pub(super) seated: &'m [(TextRange, TextRange)],
    pub(super) source: &'src Source,
    /// The statement the walk is inside, the scope a keyword or
    /// parameter run forms over, the module ahead of any.
    pub(super) stmt: TextRange,
    pub(super) stranding: Stranding,
    /// The owner and range of each body whose statement runs a completion
    /// formed afresh. The table drops every carried run over one of these
    /// bodies.
    pub(super) whole: Vec<(TextRange, TextRange)>,
}

impl<'src> ReserveVisitor<'src, '_> {
    /// Forms the runs over the assignments in a body, in source order
    /// or the order a reorder rule seats them in. A lone assignment
    /// still receives its own buffer.
    fn record_statements(&mut self, body: &'src [Stmt], seating: Option<&[(usize, bool)]>) {
        let measure = self.measure;
        let joins = |stmt: &'src Stmt| measure.joins(stmt);
        let rows = || match seating {
            Some(rows) => {
                itertools::Either::Left(rows.iter().map(|&(slot, below)| (&body[slot], below)))
            }
            None => itertools::Either::Right(self.source.adjacent_rows(body)),
        };
        let kind = Rows::Statements(body);
        if measure.colons.is_some() && body.iter().any(Stmt::is_ann_assign_stmt) {
            let groups = colon_targets::annotated_assignment_groups(
                self.source,
                AlignColons::SLUG,
                rows(),
                self.stranding,
                joins,
            );
            self.colons
                .extend(runs(groups, kind, self.stmt, seating.is_some()));
        }
        let groups =
            equal_targets::assignment_groups(self.source, self.rule, rows(), self.stranding, joins);
        self.runs
            .extend(runs(groups, kind, self.stmt, seating.is_some()));
    }
}

impl<'src> Visitor<'src> for ReserveVisitor<'src, '_> {
    /// Forms `body`'s statement runs over the whole body, or over the
    /// slices a completion names, and descends into every statement or
    /// into those its windows reach. A completion forms afresh every run
    /// of a body a reorder rule seats now or seated when the table was
    /// carried.
    fn visit_body(&mut self, body: &'src [Stmt]) {
        let owner = self.stmt;
        let Some(range) = body.first().zip(body.last()).map(|(first, last)| {
            TextRange::new(self.source.text().line_start(first.start()), last.end())
        }) else {
            return;
        };
        let mut assignments = body
            .iter()
            .filter(|stmt| stmt.is_ann_assign_stmt() || assigned_value(stmt).is_some());
        let (rows, seating) = match (assignments.next(), assignments.next()) {
            (_, Some(_)) => (body, self.measure.seating(body, self.scope)),
            (Some(stmt), None) => (std::slice::from_ref(stmt), None),
            (None, None) => (&body[..0], None),
        };
        let seated = seating.is_some()
            || self
                .seated
                .iter()
                .any(|&(stmt, span)| stmt == owner && range.contains_range(span));
        if let Some(reform) = self.reform
            && !seated
        {
            if !rows.is_empty() {
                for slice in reform.slices(owner, rows) {
                    self.record_statements(&rows[slice], None);
                }
            }
        } else {
            if self.reform.is_some() {
                self.whole.push((owner, range));
            }
            if !rows.is_empty() {
                self.record_statements(rows, seating);
            }
        }
        for stmt in body {
            if self
                .reform
                .is_none_or(|reform| overlaps(stmt.range(), &reform.windows))
            {
                self.visit_stmt(stmt);
            }
        }
    }

    fn visit_expr(&mut self, expr: &'src Expr) {
        if let Expr::Call(call) = expr
            && !call.arguments.keywords.is_empty()
        {
            let groups =
                equal_targets::keyword_groups(self.source, self.rule, call, true, self.stranding);
            self.runs.extend(runs(
                groups,
                Rows::Keywords(&call.arguments.keywords),
                self.stmt,
                false,
            ));
        }
        walk_expr(self, expr);
    }

    /// Leaves a replacement field unwalked.
    fn visit_interpolated_string_element(&mut self, _: &'src InterpolatedStringElement) {}

    fn visit_stmt(&mut self, stmt: &'src Stmt) {
        let outer = std::mem::replace(&mut self.stmt, stmt.range());
        let outer_scope = self.scope;
        match stmt {
            Stmt::ClassDef(_) => self.scope = BodyScope::Class,
            Stmt::FunctionDef(def) => {
                self.scope = BodyScope::Function;
                let groups = equal_targets::parameter_groups(
                    self.source,
                    self.rule,
                    &def.parameters,
                    self.stranding,
                );
                self.runs.extend(runs(
                    groups,
                    Rows::Parameters(&def.parameters),
                    stmt.range(),
                    false,
                ));
            }
            _ => {}
        }
        walk::walk_stmt(self, stmt);
        self.scope = outer_scope;
        self.stmt = outer;
    }
}

/// The source-ordered rows behind a run, even where its members
/// have been reseated. Only a capped candidate reads their values.
#[derive(Clone, Copy)]
pub(super) enum Rows<'src> {
    Keywords(&'src [Keyword]),
    Parameters(&'src Parameters),
    Statements(&'src [Stmt]),
}

impl<'src> Rows<'src> {
    /// The value at the end of a member's post-operator gap, and the
    /// node enclosing its parentheses.
    pub(super) fn value(self, start: TextSize) -> Option<(&'src Expr, AnyNodeRef<'src>)> {
        match self {
            Self::Keywords(keywords) => {
                let keyword = item_holding(keywords, start)?;
                Some((&keyword.value, keyword.into()))
            }
            Self::Parameters(params) => {
                let param = item_holding(&params.kwonlyargs, start)
                    .or_else(|| item_holding(&params.args, start))
                    .or_else(|| item_holding(&params.posonlyargs, start))?;
                Some((param.default.as_deref()?, param.into()))
            }
            Self::Statements(body) => {
                let stmt = item_holding(body, start)?;
                Some((assigned_value(stmt)?, stmt.into()))
            }
        }
    }
}

/// One collected alignment run, scoped to the enclosing statement
/// or to the module itself for a module-body run.
pub(super) struct Run<'src> {
    pub(super) members: Vec<aligner::Member>,
    pub(super) rows: Rows<'src>,
    pub(super) scope: TextRange,
    /// True for a run formed over a body a reorder rule seats other than
    /// as written.
    pub(super) seated: bool,
}

/// Builds one run per group, retaining its source rows, scope, and seating.
fn runs(
    groups: Vec<Vec<aligner::Member>>,
    rows: Rows<'_>,
    scope: TextRange,
    seated: bool,
) -> impl Iterator<Item = Run<'_>> {
    groups.into_iter().map(move |members| Run {
        members,
        rows,
        scope,
        seated,
    })
}
