//! The walk closing each outermost fractured bracketed construct
//! beneath one leaf expression, collecting the join each one takes.

use std::borrow::Cow;

use ruff_diagnostics::Edit;
use ruff_python_ast::{
    Expr,
    visitor::{Visitor as AstVisitor, walk_expr},
};
use ruff_text_size::{Ranged, TextRange};

use super::{Column, render::Writer};
use crate::primitives::layout::{is_collapsible, is_fractured};

/// Collects the join closing each outermost fractured bracketed
/// construct beneath one leaf expression, a call's argument list taking
/// its one-row `(...)` form and a literal, subscript, or comprehension
/// its own. `reachable` clears where any fractured construct beneath
/// the leaf, a nested one included, reaches no single row, leaving the
/// whole leaf without a form.
pub(super) struct Joiner<'a, 'w> {
    pub(super) edits: Vec<Edit>,
    pub(super) reachable: bool,
    pub(super) writer: &'w Writer<'a>,
}

impl<'ast> AstVisitor<'ast> for Joiner<'_, '_> {
    /// Records the join for each outermost fractured construct at or
    /// beneath `expr` where every construct beneath it closes, clearing
    /// `reachable` where one does not. A closed call's callee is visited
    /// next, since it lies outside the argument list the join covers.
    fn visit_expr(&mut self, expr: &'ast Expr) {
        if !self.reachable {
            return;
        }
        let Some(range) = self.writer.fractured(expr) else {
            walk_expr(self, expr);
            return;
        };
        let form = self
            .writer
            .closes_all(expr)
            .then(|| self.writer.closed(expr, range))
            .flatten();
        let Some(form) = form else {
            self.reachable = false;
            return;
        };
        self.edits.push(Edit::range_replacement(form, range));
        if let Expr::Call(call) = expr {
            self.visit_expr(&call.func);
        }
    }
}

/// Reads [`Writer::closes_all`] over each expression directly beneath
/// the one it walks, `all` clearing at the first that does not close.
struct Closing<'a, 'w> {
    all: bool,
    writer: &'w Writer<'a>,
}

impl<'ast> AstVisitor<'ast> for Closing<'_, '_> {
    fn visit_expr(&mut self, expr: &'ast Expr) {
        if self.all {
            self.all = self.writer.closes_all(expr);
        }
    }
}

impl Writer<'_> {
    /// The one-row text closing `range`, `None` where none exists. An
    /// argument list already carrying the flush column shape the explode
    /// path emits holds that shape, the same reading `is_fractured` gives
    /// a list a join could close.
    fn closed(&self, expr: &Expr, range: TextRange) -> Option<String> {
        let Expr::Call(call) = expr else {
            return self.formed(expr, range, Column::Holds).map(Cow::into_owned);
        };
        is_fractured(self.source, range)
            .then(|| self.arguments_form(&call.arguments))
            .flatten()
    }

    /// True where every fractured construct at or beneath `expr` closes,
    /// read once per node and kept in [`Writer::closes`].
    fn closes_all(&self, expr: &Expr) -> bool {
        let key = std::ptr::from_ref(expr);
        if let Some(&all) = self.closes.borrow().get(&key) {
            return all;
        }
        let mut beneath = Closing {
            all: true,
            writer: self,
        };
        walk_expr(&mut beneath, expr);
        let all = beneath.all
            && self
                .fractured(expr)
                .is_none_or(|range| self.closed(expr, range).is_some());
        self.closes.borrow_mut().insert(key, all);
        all
    }

    /// The range a fractured bracketed construct at `expr` closes over,
    /// `None` where `expr` carries no such construct or holds no break.
    fn fractured(&self, expr: &Expr) -> Option<TextRange> {
        let range = match expr {
            Expr::Call(call) => call.arguments.range(),
            _ if is_collapsible(expr) => expr.range(),
            _ => return None,
        };
        self.source.contains_line_break(range).then_some(range)
    }
}
