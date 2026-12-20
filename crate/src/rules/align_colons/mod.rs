//! Pads the space before `:` so consecutive dict entries, annotated
//! assignments, annotated parameters, and docstring entries share one
//! column, leaving a lone row, a one-line group, or rows at different
//! baselines to `strip_stranded_padding`. Every aligned `:` keeps one
//! space before it. In the dict, annotation, and parameter contexts the
//! space after it shrinks to one, and a row that would run past
//! `code_line_length` starts a new column. A docstring run aligns under
//! no line limit, padding its parenthesized types onto a column of their
//! own before the `:` column is measured, and resolves as it would under
//! `max-shift = 0` when `align-docstring-entries` is off.

use itertools::Itertools;
use ruff_diagnostics::Edit;
use ruff_python_ast::{
    Expr,
    visitor::{Visitor, walk_expr, walk_stmt},
};
use ruff_text_size::{Ranged, TextRange};

use crate::{
    config::{Config, MaxShift},
    primitives::{
        aligner,
        colon_targets::{ColonEmitter, EntryColumns},
        padding::Stranding,
        range::{covers, merged_spans},
        reserve,
    },
    rules::{Rule, RuleId},
    source::Source,
};

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct AlignColons {
    docstring_settings: aligner::Settings,
    reservations: reserve::Reservations,
    settings: aligner::Settings,
    stranding: Stranding,
    type_settings: aligner::Settings,
}

impl AlignColons {
    pub(crate) const MESSAGE: &'static str = "align consecutive `:` separators";

    pub(crate) const PRESERVES_BINDINGS: bool = true;

    pub(crate) const PRESERVES_TREE: bool = false;

    pub(crate) fn from_config(config: &Config) -> Self {
        let align_colons = &config.rules.align_colons;
        let docstring_shift = if align_colons.align_docstring_entries {
            align_colons.max_shift
        } else {
            MaxShift::NoShift
        };
        let type_settings = aligner::Settings::aligned(docstring_shift);
        Self {
            docstring_settings: type_settings.with_singleton_strip(),
            reservations: config.equals_reservations(),
            settings: config.colon_settings(),
            stranding: config.stranded_padding(),
            type_settings,
        }
    }

    /// Returns the emitter once it has walked the `:` contexts in
    /// `source`, walking docstrings only when `include_docstrings` is
    /// set.
    fn walked<'a>(&'a self, source: &'a Source, include_docstrings: bool) -> Emitter<'a> {
        let mut emitter = Emitter {
            dicts: Vec::new(),
            include_docstrings,
            rule: self,
            walker: aligner::AlignWalker::new(source, self.settings, Self::SLUG),
        };
        emitter.walker.set_reservations(&self.reservations);
        emitter.walk(source);
        emitter
    }

    /// Returns the edits this rule writes inside the dict literals of
    /// `source`, ascending by start. A rule measuring a dict entry's row
    /// reads them beside the padding `strip-stranded-padding` drops.
    pub(crate) fn dict_padding(&self, source: &Source) -> Vec<Edit> {
        if !has_multiline_dict(source) {
            return Vec::new();
        }
        let Emitter { dicts, walker, .. } = self.walked(source, false);
        let dicts = merged_spans(dicts);
        walker
            .into_groups()
            .into_iter()
            .flatten()
            .filter(|edit| covers(edit.range(), &dicts))
            .sorted_by_key(Ranged::start)
            .collect()
    }
}

impl Rule for AlignColons {
    fn apply(&self, source: &Source) -> Vec<Vec<Edit>> {
        self.walked(source, true).walker.into_groups()
    }

    fn id(&self) -> RuleId {
        Self::SLUG
    }
}

/// True where `source` carries at least one non-empty dict literal
/// spanning rows, the only dict shape that can hold edits emitted by
/// `align-colons`.
fn has_multiline_dict(source: &Source) -> bool {
    struct Finder<'a> {
        found: bool,
        source: &'a Source,
    }
    impl<'a> Visitor<'a> for Finder<'a> {
        fn visit_expr(&mut self, expr: &'a Expr) {
            if self.found {
                return;
            }
            if let Expr::Dict(dict) = expr
                && !dict.items.is_empty()
                && self.source.contains_line_break(dict.range())
            {
                self.found = true;
                return;
            }
            walk_expr(self, expr);
        }

        fn visit_stmt(&mut self, stmt: &'a ruff_python_ast::Stmt) {
            if !self.found {
                walk_stmt(self, stmt);
            }
        }
    }
    let mut finder = Finder {
        found: false,
        source,
    };
    finder.visit_body(&source.ast().body);
    finder.found
}

/// Walks the `:` contexts, recording the span of each dict whose entries
/// it reaches.
struct Emitter<'a> {
    dicts: Vec<TextRange>,
    include_docstrings: bool,
    rule: &'a AlignColons,
    walker: aligner::AlignWalker<'a>,
}

impl ColonEmitter for Emitter<'_> {
    fn dict_entries(&mut self, dict: TextRange, members: &[aligner::Member]) {
        self.dicts.push(dict);
        self.handle(members);
    }

    /// Seats the type-group column first, then the `:` column against
    /// the widths that padding leaves, recording both as one fix group.
    /// The type-group column takes no singleton strip, collapsing to
    /// its one-space buffer.
    fn docstring_entries(&mut self, run: &EntryColumns) {
        let (parens, colons) = run.settled_columns(self.walker.source, self.rule.type_settings);
        let mut edits = self
            .walker
            .column_or_buffer_edits(self.rule.type_settings, &parens);
        edits.extend(
            self.walker
                .candidate_edits_under(self.rule.docstring_settings, &colons),
        );
        self.walker.push_group(edits);
    }

    fn handle(&mut self, members: &[aligner::Member]) {
        self.walker.emit_if_candidate(members);
    }

    fn match_arms(&mut self, _: &[aligner::Member]) {}

    fn rule(&self) -> RuleId {
        self.walker.rule
    }

    fn stranding(&self) -> Stranding {
        self.rule.stranding
    }

    fn walks_docstrings(&self) -> bool {
        self.include_docstrings
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::parse;

    #[test]
    fn dict_padding_skips_dict_free_sources_and_docstrings() {
        let rule = AlignColons::from_config(&Config::default());
        let no_dicts = parse(
            "def f(a: int, bbb: str):\n    \"\"\"Doc.\n\n    Args:\n        x: one\n        yy: two\n    \"\"\"\n    return {'k': 1}\n",
        );
        assert!(rule.dict_padding(&no_dicts).is_empty());

        let with_dict = parse(
            "def f():\n    \"\"\"Doc.\n\n    Args:\n        x: one\n        yy: two\n    \"\"\"\n    return {\n        'a': 1,\n        'bbb': 2,\n    }\n",
        );
        assert_eq!(rule.dict_padding(&with_dict).len(), 2);
    }
}
