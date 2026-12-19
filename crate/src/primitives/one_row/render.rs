//! Serializes an expression tree onto one row.

use std::{
    borrow::Cow,
    cell::{Cell, RefCell},
};

use ruff_python_ast::{
    AnyNodeRef, ArgOrKeyword, Arguments, Comprehension, Expr, ExprDict,
    visitor::Visitor as AstVisitor,
};
use ruff_text_size::{Ranged, TextRange};
use rustc_hash::FxHashMap;

use super::{Column, Settings, walk::Joiner};
use crate::{
    primitives::{
        comparison::narrowing_edits_within,
        edit::apply_inline_edits,
        fracture::outermost,
        inline::{folded_line_form, spans_rows},
        walk::{Interpolations, any_over_expr_within},
    },
    source::Source,
};

/// Each leaf's one-row form a [`Writer`] has read, keyed by the leaf's
/// node and the range written over it.
type LeafForms<'a> = FxHashMap<(*const Expr, TextRange), Option<Cow<'a, str>>>;

/// Serializes an expression tree onto one row, each method writing into
/// the caller's buffer and returning `None` where its subtree reaches no
/// one-row form. A writer serves one layout and caches three readings.
/// `leaves` holds each leaf's form by node and range, so a leaf beneath
/// several closing calls is written once. `closes` holds whether every
/// fractured construct at or beneath a node closes, and `clean` the last
/// range a walk found free of reopened constructs and interpolated
/// strings.
pub(super) struct Writer<'a> {
    clean: Cell<Option<TextRange>>,
    pub(super) closes: RefCell<FxHashMap<*const Expr, bool>>,
    leaves: RefCell<LeafForms<'a>>,
    settings: Settings<'a>,
    pub(super) source: &'a Source,
}

impl<'a> Writer<'a> {
    /// A writer under `settings` over `source`, holding nothing read yet.
    pub(super) fn new(settings: Settings<'a>, source: &'a Source) -> Self {
        Self {
            clean: Cell::default(),
            closes: RefCell::default(),
            leaves: RefCell::default(),
            settings,
            source,
        }
    }

    /// True where no one-row form is written for `expr` over `range`,
    /// covering its own flush column under `Column::Holds`, a comment
    /// falling inside the range, and a later rule reopening it.
    fn blocked(&self, expr: &Expr, range: TextRange, hold: Column) -> bool {
        (hold == Column::Holds && self.settings.holds_its_column(self.source, expr))
            || !self
                .source
                .comment_ranges()
                .comments_in_range(range)
                .is_empty()
            || self.reopens(expr)
    }

    /// The one-row form of a leaf, meaning an expression the dispatch in
    /// [`Self::write`] does not itself rebuild, read once per node and
    /// range and kept for the rest of the layout.
    fn leaf_form(&self, expr: &Expr, range: TextRange) -> Option<Cow<'a, str>> {
        let key = (std::ptr::from_ref(expr), range);
        if let Some(form) = self.leaves.borrow().get(&key) {
            return form.clone();
        }
        let form = self.render_leaf(expr, range);
        self.leaves.borrow_mut().insert(key, form.clone());
        form
    }

    /// `expr` rewritten from its children onto one row, `None` where
    /// the rewrite reaches no single row.
    fn rebuilt(&self, expr: &Expr) -> Option<Cow<'a, str>> {
        let mut out = String::new();
        self.write(&mut out, expr, expr.into())?;
        (!spans_rows(&out)).then_some(Cow::Owned(out))
    }

    /// [`Self::leaf_form`] without its cache. A leaf written on one row stays
    /// as written. An operator tree over atoms soft-wrapped across rows
    /// folds its break through [`narrowing_edits_within`], skipping any
    /// span a forecast rewrite replaces. Every other leaf reaches one row
    /// by closing each outermost bracketed construct beneath it, whether
    /// that is a call's argument list or a literal the author fractured,
    /// and a construct closes only where every one beneath it closes. A
    /// break no close reaches leaves `None`.
    fn render_leaf(&self, expr: &Expr, range: TextRange) -> Option<Cow<'a, str>> {
        let slice = self.source.slice(range);
        if !spans_rows(slice) {
            return Some(Cow::Borrowed(slice));
        }
        let narrowing = narrowing_edits_within(self.source, expr, self.settings.rewrites);
        let narrowed = apply_inline_edits(self.source, range, &narrowing);
        if let Some(folded) = folded_line_form(self.source, expr, &narrowed) {
            return Some(Cow::Owned(folded.into_owned()));
        }
        // Reading the leaf whole first marks its range clean unless it
        // holds an interpolated string, so each form the joins below write
        // skips the reopen walk.
        self.reopens(expr);
        let mut joiner = Joiner {
            edits: Vec::new(),
            reachable: true,
            writer: self,
        };
        joiner.visit_expr(expr);
        if !joiner.reachable {
            return None;
        }
        let joined = apply_inline_edits(self.source, range, &outermost(joiner.edits));
        (!spans_rows(&joined)).then_some(joined)
    }

    /// [`Settings::reopens`], answered `false` without a walk for an
    /// expression inside [`Self::clean`]. A walk finding no reopened
    /// construct marks its range clean only where it also met no
    /// interpolated string, since the walk leaves each replacement field
    /// unread.
    fn reopens(&self, expr: &Expr) -> bool {
        let range = expr.range();
        if self
            .clean
            .get()
            .is_some_and(|clean| clean.contains_range(range))
        {
            return false;
        }
        let mut interpolates = false;
        let reopens = any_over_expr_within(expr, Interpolations::Skip, |e| {
            interpolates |= e.is_f_string_expr() || e.is_t_string_expr();
            self.settings.reopens_itself(self.source, e)
        });
        if !reopens && !interpolates {
            self.clean.set(Some(range));
        }
        reopens
    }

    /// Appends `expr`'s one-row serialization to `out`, dispatching on
    /// its shape and descending through [`Self::write_child`]. `parent`
    /// is the immediate enclosing AST node, read for paren recovery on
    /// non-collection leaves.
    fn write(&self, out: &mut String, expr: &Expr, parent: AnyNodeRef) -> Option<()> {
        let here = AnyNodeRef::from(expr);
        match expr {
            Expr::Dict(d) => self.write_dict(out, d, here),
            Expr::DictComp(c) => self.write_comprehension(
                out,
                Some(('{', '}')),
                c.key.as_deref(),
                &c.value,
                &c.generators,
                here,
            ),
            Expr::Generator(c) => {
                let brackets = c.parenthesized.then_some(('(', ')'));
                self.write_comprehension(out, brackets, None, &c.elt, &c.generators, here)
            }
            Expr::List(l) => self.write_seq(out, Some(('[', ']')), &l.elts, here, false),
            Expr::ListComp(c) => {
                self.write_comprehension(out, Some(('[', ']')), None, &c.elt, &c.generators, here)
            }
            Expr::Set(s) => self.write_seq(out, Some(('{', '}')), &s.elts, here, false),
            Expr::SetComp(c) => {
                self.write_comprehension(out, Some(('{', '}')), None, &c.elt, &c.generators, here)
            }
            Expr::Subscript(s) => {
                self.write_child(out, &s.value, here)?;
                out.push('[');
                self.write_child(out, &s.slice, here)?;
                out.push(']');
                Some(())
            }
            Expr::Tuple(t) => {
                let brackets = t.parenthesized.then_some(('(', ')'));
                self.write_seq(out, brackets, &t.elts, here, t.len() == 1)
            }
            _ => {
                let range = self.source.paren_aware_range(expr.into(), parent);
                out.push_str(&self.leaf_form(expr, range)?);
                Some(())
            }
        }
    }

    /// Appends one top-level call argument to `out`, its grouping parens
    /// recovered only where its own text spans rows.
    fn write_argument(&self, out: &mut String, expr: &Expr, parent: AnyNodeRef) -> Option<()> {
        let range = self.source.spanning_paren_range(expr.into(), parent);
        out.push_str(&self.formed(expr, range, Column::Holds)?);
        Some(())
    }

    /// Appends a child `expr`'s one-row serialization to `out`, a held
    /// flush column leaving the enclosing form unreachable.
    fn write_child(&self, out: &mut String, expr: &Expr, parent: AnyNodeRef) -> Option<()> {
        if self.settings.holds_its_column(self.source, expr) {
            return None;
        }
        self.write(out, expr, parent)
    }

    /// Appends a comprehension's bracketed one-row form to `out`: an
    /// optional `key: ` head, the element, then the clause chain,
    /// wrapped in `brackets`. A `None` bracket carries the bare
    /// generator whose call parens stand in, a `Some` key the dict
    /// comprehension's head.
    fn write_comprehension(
        &self,
        out: &mut String,
        brackets: Option<(char, char)>,
        key: Option<&Expr>,
        element: &Expr,
        generators: &[Comprehension],
        parent: AnyNodeRef,
    ) -> Option<()> {
        let (open, close) = brackets.unzip();
        out.extend(open);
        if let Some(key) = key {
            self.write_child(out, key, parent)?;
            out.push_str(": ");
        }
        self.write_child(out, element, parent)?;
        for generator in generators {
            out.push_str(if generator.is_async {
                " async for "
            } else {
                " for "
            });
            self.write_child(out, &generator.target, parent)?;
            out.push_str(" in ");
            self.write_child(out, &generator.iter, parent)?;
            for condition in &generator.ifs {
                out.push_str(" if ");
                self.write_child(out, condition, parent)?;
            }
        }
        out.extend(close);
        Some(())
    }

    /// Writes `d`'s one-row form into `out` as `{k: v, ...}`, emitting
    /// `**v` for a `None`-keyed unpacking item. A key always joins
    /// whereas a value may hold its column. `parent` is the dict itself,
    /// threaded into each child for paren recovery on non-collection
    /// leaves.
    fn write_dict(&self, out: &mut String, d: &ExprDict, parent: AnyNodeRef) -> Option<()> {
        out.push('{');
        write_joined(out, d.iter(), |out, item| {
            match &item.key {
                Some(key) => {
                    self.write(out, key, parent)?;
                    out.push_str(": ");
                }
                None => out.push_str("**"),
            }
            self.write_child(out, &item.value, parent)
        })?;
        out.push('}');
        Some(())
    }

    /// Writes `elts` joined by `", "` into `out`, optionally wrapped in
    /// a bracket pair and optionally followed by a trailing comma. The
    /// trailing comma carries the 1-tuple `(x,)` case.
    fn write_seq(
        &self,
        out: &mut String,
        brackets: Option<(char, char)>,
        elts: &[Expr],
        parent: AnyNodeRef,
        trailing_comma: bool,
    ) -> Option<()> {
        let (open, close) = brackets.unzip();
        out.extend(open);
        write_joined(out, elts, |out, e| self.write_child(out, e, parent))?;
        if trailing_comma {
            out.push(',');
        }
        out.extend(close);
        Some(())
    }

    /// The one-row `(...)` form of `arguments`, `None` where no one-row
    /// form exists. [`Settings::arguments_form`] returns it through a
    /// fresh writer.
    pub(super) fn arguments_form(&self, arguments: &Arguments) -> Option<String> {
        if self.source.intersects_comment(arguments.inner_range()) {
            return None;
        }
        let mut out = String::from("(");
        write_joined(
            &mut out,
            arguments.iter_source_order(),
            |out, arg| match arg {
                ArgOrKeyword::Arg(expr) => self.write_argument(out, expr, arguments.into()),
                ArgOrKeyword::Keyword(kw) => {
                    match &kw.arg {
                        Some(name) => {
                            out.push_str(name);
                            out.push('=');
                        }
                        None => out.push_str("**"),
                    }
                    self.write_argument(out, &kw.value, kw.into())
                }
            },
        )?;
        out.push(')');
        Some(out)
    }

    /// `expr` rebuilt from its children at the canonical spacing over
    /// `range`, whatever the source wrote inside it. `None` where a
    /// guard blocks the form or the rebuild reaches no single row.
    pub(super) fn condensed(
        &self,
        expr: &Expr,
        range: TextRange,
        hold: Column,
    ) -> Option<Cow<'a, str>> {
        if self.blocked(expr, range, hold) {
            return None;
        }
        self.rebuilt(expr)
    }

    /// `expr`'s one-row form over `range`, borrowing the source slice
    /// where that range is already written flat and rebuilding it from
    /// the children otherwise. `hold` reaches `expr` itself, every child
    /// beneath it holding its own flush column either way.
    pub(super) fn formed(
        &self,
        expr: &Expr,
        range: TextRange,
        hold: Column,
    ) -> Option<Cow<'a, str>> {
        if self.blocked(expr, range, hold) {
            return None;
        }
        if !self.source.contains_line_break(range) {
            return Some(Cow::Borrowed(self.source.slice(range)));
        }
        self.rebuilt(expr)
    }
}

/// Writes each of `items` through `write` into `out`, `", "` between
/// them, stopping at the first item reaching no one-row form.
fn write_joined<T>(
    out: &mut String,
    items: impl IntoIterator<Item = T>,
    mut write: impl FnMut(&mut String, T) -> Option<()>,
) -> Option<()> {
    for (i, item) in items.into_iter().enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        write(out, item)?;
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        config::Config,
        testing::{first_expr, parse},
    };

    #[test]
    fn reopens_reads_a_replacement_field_beneath_an_expression_it_passed() {
        let source = parse("[f\"{helper(a=1, b=2, c=3, d=4)}\"]");
        let writer = Writer::new(Settings::from(&Config::default()), &source);
        let list = first_expr(&source);
        let call = &list.as_list_expr().expect("a list").elts[0]
            .as_f_string_expr()
            .expect("an f-string")
            .value
            .f_strings()
            .flat_map(|fstring| fstring.elements.interpolations())
            .next()
            .expect("a replacement field")
            .expression;
        assert!(!writer.reopens(list));
        assert!(writer.reopens(call));
        assert_eq!(writer.clean.get(), None);
    }

    #[test]
    fn reopens_marks_a_clean_range_the_reads_beneath_it_answer_from() {
        let source = parse("[a, [b, c]]");
        let writer = Writer::new(Settings::from(&Config::default()), &source);
        let list = first_expr(&source);
        let inner = &list.as_list_expr().expect("a list").elts[1];

        assert!(!writer.reopens(list));
        assert_eq!(writer.clean.get(), Some(list.range()));
        assert!(!writer.reopens(inner));
        assert_eq!(writer.clean.get(), Some(list.range()));
    }
}
