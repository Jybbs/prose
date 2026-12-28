//! Converts printf-style `%` interpolation and `str.format()` calls to
//! f-strings, holding every template whose two forms would not render
//! alike, every template that would reorder, repeat, or drop an
//! effectful value or render another value ahead of it, every value a
//! replacement field cannot carry, every construct carrying a comment,
//! and every rewrite whose rows run past the budget once every rewrite
//! on them lands and `strip-stranded-padding` clears their padding.

use ruff_diagnostics::Edit;
use ruff_python_ast::{AnyNodeRef, Expr, PythonVersion};
use ruff_text_size::{Ranged, TextRange};

use crate::{
    config::Config,
    primitives::{
        edit::{narrowed_replacement, padded, singleton_groups},
        fracture::outermost,
        inline::rows_within,
        padding::Stranding,
        walk::{Interpolations, filter_map_over_parented_exprs},
    },
    rules::{Rule, RuleId},
    source::Source,
};

mod field;
mod format_call;
mod literal;
mod percent;
mod spec;

/// The release f-strings landed in.
const FSTRING_FLOOR: PythonVersion = PythonVersion { major: 3, minor: 6 };

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct PreferFstring {
    code_line_length: usize,
    percent: bool,
    str_format: bool,
    stranding: Stranding,
}

impl PreferFstring {
    pub(crate) const MESSAGE: &'static str =
        "convert `%` or `str.format()` interpolation to an f-string";

    pub(crate) const PRESERVES_BINDINGS: bool = false;

    pub(crate) const PRESERVES_TREE: bool = false;

    pub(crate) fn from_config(config: &Config) -> Self {
        let facets = &config.rules.prefer_fstring;
        let targets = facets.enabled
            && config
                .target_version
                .is_some_and(|target| target >= FSTRING_FLOOR);
        Self {
            code_line_length: config.code_width(),
            percent: facets.rewrite_percent && targets,
            str_format: facets.rewrite_str_format && targets,
            stranding: config.stranded_padding(),
        }
    }

    /// The edit rewriting `expr` as an f-string beside the span it
    /// replaces, `None` when the shape declines, when its facet is off,
    /// and when a comment sits inside the construct. The replaced span
    /// takes in a grouping pair the f-string leaves redundant, holding
    /// that pair wherever a comment sits inside it.
    fn rewrite(
        &self,
        source: &Source,
        expr: &Expr,
        parent: AnyNodeRef,
    ) -> Option<(TextRange, Edit)> {
        let text = match expr {
            Expr::BinOp(binop) if self.percent => percent::rewritten(source, binop),
            Expr::Call(call) if self.str_format => format_call::rewritten(source, call),
            _ => None,
        }?;
        if !source
            .comment_ranges()
            .comments_in_range(expr.range())
            .is_empty()
        {
            return None;
        }
        let grouped = source.paren_aware_range(expr.into(), parent);
        let span = if source.intersects_comment(grouped) {
            expr.range()
        } else {
            grouped
        };
        let text = padded(source, span.start(), text);
        narrowed_replacement(source, span, text).map(|edit| (span, edit))
    }

    /// Each rewrite over `source` beside the span it replaces, ascending,
    /// none where both facets are off.
    fn rewrites(&self, source: &Source) -> Vec<(TextRange, Edit)> {
        if !self.percent && !self.str_format {
            return Vec::new();
        }
        let mut rewrites =
            filter_map_over_parented_exprs(source.ast(), Interpolations::Skip, |expr, parent| {
                self.rewrite(source, expr, parent)
            });
        rewrites.sort_unstable_by_key(|(_, edit)| edit.start());
        rewrites
    }

    /// Every edit [`apply`](Rule::apply) would emit over `source` were
    /// no row held to the budget, ascending, leaving out each rewrite
    /// whose replaced span covers a line break. A rule measuring ahead
    /// of this one reads a `%` or `str.format()` interpolation at the
    /// width of the f-string it becomes.
    pub(crate) fn forecast(&self, source: &Source) -> Vec<Edit> {
        self.rewrites(source)
            .into_iter()
            .filter(|(span, _)| !source.contains_line_break(*span))
            .map(|(_, edit)| edit)
            .collect()
    }
}

/// One replacement field's read of the value at `index`, `accessed`
/// where an attribute or index follows the value and `formatted` where
/// the field carries a format spec.
struct FieldRead {
    accessed: bool,
    formatted: bool,
    index: usize,
}

/// True where the f-string renders `values` as the original does,
/// `reads` giving each field's read in template order. The original
/// evaluates every value before it renders the first field, whereas an
/// f-string renders each field before it evaluates the next value.
///
/// Every value is read, and [`simple`] ones repeat and trade places
/// freely until an effect runs, which is either of these:
///
/// - A value that is not simple can rebind a name, mutate an object, or
///   raise. At most one passes, read once, with only literals ahead of
///   it in both orders, each rendered with no accessor or format spec
///   that could raise first. Rendering it can run a `__str__`, a
///   `__repr__`, or a `__format__`, so only literals are read past it.
/// - An accessor can run a property or a `__getitem__`, so only literals
///   are read past the first one.
fn evaluates_in_order(values: &[&Expr], reads: &[FieldRead]) -> bool {
    let literal = |read: &FieldRead| values[read.index].is_literal_expr();
    if !(0..values.len()).all(|index| reads.iter().any(|read| read.index == index)) {
        return false;
    }
    if let Some(at) = reads.iter().position(|read| !simple(values[read.index])) {
        let ahead_is_inert = values[..reads[at].index]
            .iter()
            .all(|value| value.is_literal_expr())
            && reads[..at]
                .iter()
                .all(|read| literal(read) && !read.accessed && !read.formatted);
        if !ahead_is_inert || !reads[at + 1..].iter().all(literal) {
            return false;
        }
    }
    reads
        .iter()
        .skip_while(|read| !read.accessed)
        .skip(1)
        .all(literal)
}

/// True for a name or a literal, whose evaluation runs no call,
/// operator, or attribute lookup.
fn simple(value: &Expr) -> bool {
    value.is_name_expr() || value.is_literal_expr()
}

impl Rule for PreferFstring {
    fn apply(&self, source: &Source) -> Vec<Vec<Edit>> {
        let rewrites = self.rewrites(source);
        let landed = outermost(
            source
                .stranded_padding(self.stranding)
                .iter()
                .chain(rewrites.iter().map(|(_, edit)| edit))
                .cloned()
                .collect(),
        );
        singleton_groups(
            rewrites
                .into_iter()
                .filter(|(span, _)| rows_within(source, *span, &landed, self.code_line_length))
                .map(|(_, edit)| edit),
        )
    }

    fn id(&self) -> RuleId {
        Self::SLUG
    }
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroUsize;

    use rstest::rstest;

    use super::*;
    use crate::testing::{applied_text, parse};

    fn rule(version: Option<PythonVersion>) -> PreferFstring {
        PreferFstring::from_config(&Config {
            target_version: version,
            ..Config::default()
        })
    }

    /// `src` with every rewrite the rule emits applied under 3.10.
    fn run(src: &str) -> String {
        let source = parse(src);
        let edits = rule(Some(PythonVersion::PY310)).apply(&source).concat();
        applied_text(&source, edits)
    }

    #[test]
    fn a_convertible_template_inside_another_leaves_the_outer_alone() {
        assert_eq!(
            run("x = \"%s\" % (\"%s\" % (a,),)\n"),
            "x = \"%s\" % (f\"{a}\",)\n"
        );
    }

    #[test]
    fn a_disabled_rule_forecasts_nothing() {
        let mut config = Config {
            target_version: Some(PythonVersion::PY310),
            ..Config::default()
        };
        config.rules.prefer_fstring.enabled = false;
        let source = parse("x = \"%s\" % (a,)\n");
        assert!(config.fstrings().forecast(&source).is_empty());
    }

    #[test]
    fn a_keyword_abutting_the_template_keeps_its_separating_space() {
        assert_eq!(
            run("def f(x):\n    return\"%s\" % (x,)\n"),
            "def f(x):\n    return f\"{x}\"\n"
        );
    }

    #[rstest]
    #[case::past_the_budget(18, false)]
    #[case::at_the_budget(19, true)]
    #[case::one_column_under(20, true)]
    #[case::two_columns_under(21, true)]
    fn a_rewrite_reads_its_row_with_the_padding_cleared(
        #[case] width: usize,
        #[case] converts: bool,
    ) {
        let config = Config {
            code_line_length: NonZeroUsize::new(width),
            target_version: Some(PythonVersion::PY310),
            ..Config::default()
        };
        let source = parse("x = [ \"%s\" % ( alpha, ), b ]\n");
        assert_eq!(
            !PreferFstring::from_config(&config)
                .apply(&source)
                .is_empty(),
            converts
        );
    }

    #[rstest]
    #[case(None)]
    #[case(Some(PythonVersion { major: 3, minor: 5 }))]
    fn a_target_below_the_floor_holds_every_template(#[case] version: Option<PythonVersion>) {
        let source = parse("x = \"%s\" % (a,)\n");
        assert!(rule(version).apply(&source).is_empty());
    }

    #[rstest]
    #[case::a_call_reordering_its_arguments("x = \"{1}{0}\".format(next(it), next(it))\n")]
    #[case::a_mapping_read_out_of_order(
        "x = \"%(b)s%(a)s\" % {\"a\": next(it), \"b\": next(it)}\n"
    )]
    #[case::a_call_reading_an_effectful_argument_twice("x = \"{0}{0}\".format(next(it))\n")]
    #[case::a_call_dropping_an_effectful_argument("x = \"{0}\".format(a, next(it))\n")]
    #[case::a_call_repeating_a_property("x = \"{0}{0}\".format(obj.value)\n")]
    #[case::a_getter_before_a_call("x = \"{0.value}{1}\".format(obj, next(it))\n")]
    #[case::an_index_before_a_call("x = \"{0[0]}{1}\".format(obj, next(it))\n")]
    #[case::a_call_reordering_keywords("x = \"{b}{a}\".format(a=next(it), b=next(it))\n")]
    #[case::a_mapping_repeating_a_lookup("x = \"%(a)s%(a)s\" % {\"a\": obj[0]}\n")]
    #[case::a_mapping_omitting_a_call("x = \"%(a)s\" % {\"a\": key, \"b\": next(it)}\n")]
    #[case::a_mapping_reordering_operators(
        "x = \"%(b)s%(a)s\" % {\"a\": obj + 1, \"b\": obj + 2}\n"
    )]
    #[case::a_call_repeating_a_nested_binding("x = \"{0}{0}\".format([(n := n + 1)])\n")]
    #[case::a_call_reading_a_name_before_its_walrus("x = \"{1}{0}\".format(n, (n := 2))\n")]
    #[case::a_call_rereading_a_name_past_its_walrus("x = \"{0}{1}{0}\".format(n, (n := 2))\n")]
    #[case::a_mapping_reading_a_name_before_its_walrus(
        "x = \"%(b)s%(a)s\" % {\"a\": n, \"b\": (n := 2)}\n"
    )]
    #[case::a_call_mutating_an_earlier_argument("x = \"{}{}\".format(items, items.pop())\n")]
    #[case::a_mapping_mutating_an_earlier_entry(
        "x = \"%(a)s%(b)s\" % {\"a\": items, \"b\": items.pop()}\n"
    )]
    #[case::a_tuple_mutating_an_earlier_member("x = \"%s%s\" % (items, items.pop())\n")]
    #[case::a_call_mutating_an_earlier_result("x = \"{}{}\".format(next(it), next(it))\n")]
    #[case::a_property_after_a_name("x = \"{}{}\".format(items, obj.value)\n")]
    #[case::a_walrus_after_a_name("x = \"{}{}\".format(n, (n := items.pop()))\n")]
    #[case::a_name_repeated_around_a_call("x = \"{0}{1}{0}{2}\".format(key, next(it), next(it))\n")]
    #[case::a_mapping_name_repeated_around_a_call(
        "x = \"%(k)s%(v)s%(k)s\" % {\"k\": key, \"v\": next(it)}\n"
    )]
    #[case::a_name_moved_past_a_call("x = \"{1}{0}\".format(key, next(it))\n")]
    #[case::a_name_moved_ahead_of_a_call("x = \"{1}{0}\".format(next(it), key)\n")]
    #[case::a_lookup_on_a_literal_before_a_call("x = \"{0.missing}{1}\".format(1, items.pop())\n")]
    #[case::a_format_spec_on_a_literal_before_a_call("x = \"{0:s}{1}\".format(1, items.pop())\n")]
    #[case::a_numeric_conversion_on_a_literal_before_a_call("x = \"%x%s\" % (1.5, items.pop())\n")]
    #[case::a_lookup_on_a_walrus_before_a_name("x = \"{0[0]}{1}{1}\".format((a := d), n)\n")]
    #[case::a_lookup_on_a_call_before_a_name("x = \"{0.value}{1}\".format(next(it), n)\n")]
    #[case::a_lookup_before_a_name("x = \"{0[0]}{1}\".format(d, n)\n")]
    #[case::a_lookup_before_a_keyword("x = \"{row.total}{n}\".format(row=row, n=n)\n")]
    #[case::two_lookups_on_a_name("x = \"{0.first}{0.last}\".format(row)\n")]
    #[case::a_format_spec_on_a_call_before_a_name("x = \"{0:>3}{1}\".format(next(it), n)\n")]
    #[case::a_format_spec_on_a_call_before_a_keyword("x = \"{a:>3}{n}\".format(a=next(it), n=n)\n")]
    #[case::a_format_spec_on_a_call_past_a_literal(
        "x = \"{}{:>3}{}{}\".format(1, next(it), 2, n)\n"
    )]
    #[case::a_repr_of_a_call_before_a_name("x = \"{!r}{}\".format(next(it), n)\n")]
    #[case::a_str_conversion_of_a_call_before_a_name("x = \"{!s}{}\".format(next(it), n)\n")]
    #[case::a_mapping_repr_of_a_call_before_a_name(
        "x = \"%(a)r%(b)s\" % {\"a\": next(it), \"b\": n}\n"
    )]
    #[case::a_tuple_ascii_of_a_call_before_a_name("x = \"%a%s\" % (next(it), n)\n")]
    #[case::a_tuple_number_of_a_call_before_a_name("x = \"%.2f%s\" % (next(it), n)\n")]
    #[case::a_bare_call_before_a_name("x = \"{}{}\".format(next(it), n)\n")]
    #[case::a_bare_call_before_a_keyword("x = \"{a}{n}\".format(a=next(it), n=n)\n")]
    #[case::a_bare_call_before_a_name_past_a_literal("x = \"{}{}{}\".format(next(it), 1, n)\n")]
    #[case::a_bare_call_before_a_repeated_name("x = \"{0}{1}{1}\".format(next(it), key)\n")]
    #[case::a_bare_call_before_a_formatted_name("x = \"%s%.2f\" % (next(it), key)\n")]
    #[case::a_mapping_call_before_a_name("x = \"%(a)s%(b)s\" % {\"a\": next(it), \"b\": n}\n")]
    #[case::a_tuple_call_before_its_receiver("x = \"%s%s\" % (items.pop(), items)\n")]
    #[case::a_walrus_before_its_name("x = \"{}{}\".format((n := 2), n)\n")]
    #[case::a_property_before_a_name("x = \"{}{}\".format(obj.value, n)\n")]
    #[case::a_subscript_before_a_name("x = \"{}{}\".format(rows[0], n)\n")]
    #[case::an_operator_before_a_name("x = \"{}{}\".format(a + b, n)\n")]
    fn a_template_changing_when_an_effect_runs_stands(#[case] src: &str) {
        assert_eq!(run(src), src);
    }

    #[rstest]
    #[case::a_call_in_order("x = \"{}={}\".format(key, value)\n", "x = f\"{key}={value}\"\n")]
    #[case::a_mapping_in_order(
        "x = \"%(k)s=%(v)s\" % {\"k\": key, \"v\": value}\n",
        "x = f\"{key}={value}\"\n"
    )]
    #[case::a_call_reordering_inert_arguments(
        "x = \"{1}{0}\".format(key, value)\n",
        "x = f\"{value}{key}\"\n"
    )]
    #[case::a_mapping_reordering_inert_entries(
        "x = \"%(b)s%(a)s\" % {\"a\": key, \"b\": value}\n",
        "x = f\"{value}{key}\"\n"
    )]
    #[case::a_literal_repeated_past_the_effect(
        "x = \"{0}{1}{1}\".format(next(it), 1)\n",
        "x = f\"{next(it)}{1}{1}\"\n"
    )]
    #[case::a_literal_ahead_of_the_effect(
        "x = \"{}{}\".format(1, next(it))\n",
        "x = f\"{1}{next(it)}\"\n"
    )]
    #[case::a_tuple_opening_on_its_effect(
        "x = \"%s%s\" % (items.pop(), 1)\n",
        "x = f\"{items.pop()}{1}\"\n"
    )]
    #[case::a_mapping_opening_on_its_effect(
        "x = \"%(a)s%(b)s\" % {\"a\": next(it), \"b\": 1}\n",
        "x = f\"{next(it)}{1}\"\n"
    )]
    #[case::a_lone_walrus("x = \"{}!\".format((n := 2))\n", "x = f\"{(n := 2)}!\"\n")]
    #[case::a_lookup_past_a_name(
        "x = \"{}: {.total}\".format(key, row)\n",
        "x = f\"{key}: {row.total}\"\n"
    )]
    #[case::a_lookup_on_the_effect(
        "x = \"{}{.value:>4}\".format(1, next(it))\n",
        "x = f\"{1}{next(it).value:>4}\"\n"
    )]
    #[case::a_lookup_before_a_literal(
        "x = \"{0[0]}{1:d}\".format(rows, 1)\n",
        "x = f\"{rows[0]}{1:d}\"\n"
    )]
    #[case::a_format_spec_past_the_effect(
        "x = \"%s%.2f\" % (next(it), 1.5)\n",
        "x = f\"{next(it)}{1.5:.2f}\"\n"
    )]
    #[case::a_format_spec_on_a_call_before_a_literal(
        "x = \"{:>3}{:d}\".format(next(it), 1)\n",
        "x = f\"{next(it):>3}{1:d}\"\n"
    )]
    #[case::a_repr_of_a_lone_call("x = \"%r!\" % (next(it),)\n", "x = f\"{next(it)!r}!\"\n")]
    #[case::a_repr_of_a_literal_ahead_of_a_call(
        "x = \"{!r}{}\".format(1, next(it))\n",
        "x = f\"{1!r}{next(it)}\"\n"
    )]
    #[case::a_mapping_repr_of_a_name(
        "x = \"%(k)r=%(v)r\" % {\"k\": key, \"v\": value}\n",
        "x = f\"{key!r}={value!r}\"\n"
    )]
    #[case::a_format_spec_on_each_name(
        "x = \"{:>3}={:>3}\".format(key, value)\n",
        "x = f\"{key:>3}={value:>3}\"\n"
    )]
    fn a_template_keeping_every_effect_in_place_converts(
        #[case] src: &str,
        #[case] expected: &str,
    ) {
        assert_eq!(run(src), expected);
    }

    #[test]
    fn both_facets_disabled_emit_no_edits() {
        let mut config = Config {
            target_version: Some(PythonVersion::PY310),
            ..Config::default()
        };
        config.rules.prefer_fstring.rewrite_str_format = false;
        config.rules.prefer_fstring.rewrite_percent = false;
        let source = parse("x = \"%s\" % (a,)\n");
        assert!(
            PreferFstring::from_config(&config)
                .apply(&source)
                .is_empty()
        );
    }

    #[test]
    fn rewrites_sharing_a_row_are_held_to_the_budget_together() {
        let config = Config {
            code_line_length: NonZeroUsize::new(30),
            target_version: Some(PythonVersion::PY310),
            ..Config::default()
        };
        let source = parse("x = [\"{}\".format(aaaa), \"{}\".format(bbbb)]\n");
        let edits = PreferFstring::from_config(&config).apply(&source).concat();
        assert_eq!(
            applied_text(&source, edits),
            "x = [f\"{aaaa}\", f\"{bbbb}\"]\n"
        );
    }

    #[test]
    fn the_forecast_keeps_a_rewrite_past_the_budget_and_leaves_out_one_across_rows() {
        let config = Config {
            code_line_length: NonZeroUsize::new(20),
            target_version: Some(PythonVersion::PY310),
            ..Config::default()
        };
        let source = parse(
            "x = \"%s\" % (a,)\ny = \"%s and %s\" % (\n    b,\n    c,\n)\nlong_name = \"%s\" % (value,)\n",
        );
        let rule = PreferFstring::from_config(&config);
        let contents = |edits: &[Edit]| -> Vec<String> {
            edits
                .iter()
                .filter_map(Edit::content)
                .map(str::to_owned)
                .collect()
        };
        assert_eq!(
            contents(&rule.forecast(&source)),
            ["f\"{a}\"", "f\"{value}\""]
        );
        assert_eq!(
            contents(&rule.apply(&source).concat()),
            ["f\"{a}\"", "f\"{b} and {c}\""]
        );
    }
}
