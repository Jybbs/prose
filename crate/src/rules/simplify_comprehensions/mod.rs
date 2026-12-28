//! Collapses a collection constructor wrapped around a form that
//! already builds that collection, and a comprehension that copies its
//! input unchanged. `set([x for x in xs])` reaches `set(xs)`, `dict()`
//! reaches `{}`, and `tuple([1])` reaches `(1,)`. An empty sequence
//! reaches `set()` rather than a brace form, because `{}` names an empty
//! dict. A dict comprehension unpacking pairs collapses only over an
//! iterable whose members are written as lists or tuples, and a call
//! around a list or generator binding anything but plain names stands,
//! because either rewrite could otherwise raise a different exception. A
//! constructor name the module binds itself leaves every call to it
//! alone. The walk reads expressions in source order, so an enclosing
//! rewrite is recorded first and a nested candidate whose edits overlap
//! it is dropped.

use ruff_diagnostics::Edit;
use ruff_text_size::{Ranged, TextRange};

use crate::{
    config::Config,
    primitives::walk::{Interpolations, filter_map_over_exprs},
    rules::{Rule, RuleId},
    source::Source,
};

mod constructor;
mod plan;
mod render;

use self::{constructor::Constructor, plan::plan_for, render::edits_for};

#[derive(Debug)]
pub(crate) struct SimplifyComprehensions;

impl SimplifyComprehensions {
    pub(crate) const MESSAGE: &'static str = "remove a redundant collection constructor";

    pub(crate) const PRESERVES_BINDINGS: bool = false;

    pub(crate) const PRESERVES_TREE: bool = false;

    pub(crate) fn from_config(_: &Config) -> Self {
        Self
    }
}

impl Rule for SimplifyComprehensions {
    fn apply(&self, source: &Source) -> Vec<Vec<Edit>> {
        source
            .simplified_comprehensions(|| {
                let analysis = source.binding_analysis();
                let rebound: Vec<Constructor> = Constructor::ALL
                    .into_iter()
                    .filter(|ctor| analysis.binds_name(ctor.as_str()))
                    .collect();
                let mut claimed: Vec<TextRange> = Vec::new();
                filter_map_over_exprs(&source.ast().body, Interpolations::Skip, |expr| {
                    let plan = plan_for(expr, &rebound)?;
                    let edits = edits_for(source, expr, &plan)?;
                    if edits.iter().any(|edit| overlaps(&claimed, edit.range())) {
                        return None;
                    }
                    claimed.extend(edits.iter().map(Ranged::range));
                    Some(edits)
                })
            })
            .to_vec()
    }

    fn id(&self) -> RuleId {
        Self::SLUG
    }
}

/// True when `range` shares at least one byte with a recorded range.
fn overlaps(claimed: &[TextRange], range: TextRange) -> bool {
    claimed.iter().any(|held| held.ordering(range).is_eq())
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;
    use crate::testing::{applied_text, parse};

    #[rstest]
    #[case::a_repeated_name("{x: x for x, x in [(1, 2)]}")]
    #[case::a_nested_target("{k: (a, b) for k, (a, b) in [(1, [2, 3])]}")]
    #[case::an_attribute("{obj.k: v for obj.k, v in [(1, 2)]}")]
    #[case::a_mapping_literal("{k: v for k, v in {\"ab\": 7}}")]
    #[case::a_mapping_call("{k: v for k, v in get_rows()}")]
    #[case::a_list_holding_a_generator("{k: v for k, v in [row]}")]
    #[case::a_list_unpacking_its_members("{k: v for k, v in [*rows]}")]
    #[case::a_set_holding_a_generator("{k: v for k, v in {row}}")]
    #[case::a_tuple_holding_a_generator("{k: v for k, v in ((1, 2), row)}")]
    #[case::a_generator_yielding_a_name("{k: v for k, v in (row for row in rows)}")]
    #[case::a_set_comprehension_yielding_a_call("{k: v for k, v in {iter(row) for row in rows}}")]
    #[case::a_list_comprehension("{k: v for k, v in [(row.k, row.v) for row in rows]}")]
    #[case::a_list_built_before_its_keys_hash("dict([(k, v) for k, v in rows])")]
    #[case::a_list_transforming_its_unpacked_rows("dict([(k, f(v)) for k, v in rows])")]
    #[case::a_list_unpacking_in_a_second_clause(
        "dict([(k, v) for rows in tables for k, v in rows])"
    )]
    #[case::a_set_built_before_its_members_hash("set([(k, v) for k, v in list(rows)])")]
    #[case::a_set_transforming_its_unpacked_rows("set([f(k, v) for k, v in rows])")]
    #[case::a_set_assigning_an_attribute("set([obj.k for obj.k in list(rows)])")]
    #[case::a_set_assigning_a_subscript("set([seen[0] for seen[0] in list(rows)])")]
    #[case::a_generator_for_a_dict("dict((k, v) for k, v in list(rows))")]
    #[case::a_generator_for_a_list("list((k, v) for k, v in rows)")]
    #[case::a_generator_for_a_set("set((k, v) for k, v in rows)")]
    #[case::a_generator_assigning_an_attribute("list(obj.k for obj.k in rows)")]
    #[case::a_generator_holding_a_name("dict((k, v) for k, v in [row])")]
    #[case::a_generator_transforming_its_rows("dict((k, f(v)) for k, v in rows)")]
    #[case::a_generator_unpacking_a_nested_name("dict((a, b) for a, (b, c) in [(1, row)])")]
    #[case::a_generator_unpacking_in_a_second_clause(
        "set((k, v) for rows in tables for k, v in rows)"
    )]
    fn unpacking_that_changes_the_result_stays(#[case] expression: &str) {
        let source = parse(&format!("x = {expression}\n"));
        assert!(SimplifyComprehensions.apply(&source).is_empty());
    }

    #[rstest]
    #[case("[(k, v) for k, v in rows]")]
    #[case("{(k, v) for k, v in rows}")]
    #[case("dict = custom\nx = dict([(k, v) for k, v in rows])")]
    fn collecting_pairs_keeps_the_unpacking(#[case] expression: &str) {
        let source = parse(&format!("{expression}\n"));
        assert!(SimplifyComprehensions.apply(&source).is_empty());
    }

    #[rstest]
    #[case::a_literal("dict([(1, \"one\")])", "{1: \"one\"}")]
    #[case::a_repeated_name("dict((x, x) for x, x in [(1, 2)])", "{x: x for x, x in [(1, 2)]}")]
    #[case::a_generator_of_written_pairs(
        "dict((k, f(v)) for k, v in [(a, 1), (b, 2)])",
        "{k: f(v) for k, v in [(a, 1), (b, 2)]}"
    )]
    #[case::a_generator_reading_one_name(
        "dict((row.k, row.v) for row in rows)",
        "{row.k: row.v for row in rows}"
    )]
    #[case::a_dict_comprehension("dict({k: v for k, v in rows})", "{k: v for k, v in rows}")]
    #[case::a_list_copied_into_a_list(
        "list([(k, v) for k, v in rows])",
        "[(k, v) for k, v in rows]"
    )]
    #[case::a_set_copied_into_a_set("set({(k, v) for k, v in rows})", "{(k, v) for k, v in rows}")]
    #[case::a_set_reading_one_name("set([row.k for row in rows])", "{row.k for row in rows}")]
    #[case::a_list_of_lists("{k: v for k, v in [[a, 1], [b, 2]]}", "dict([[a, 1], [b, 2]])")]
    #[case::a_set_of_tuples("{k: v for k, v in {(a, 1), (b, 2)}}", "dict({(a, 1), (b, 2)})")]
    #[case::a_set_comprehension_of_tuples(
        "{k: v for k, v in {(row.k, row.v) for row in rows}}",
        "dict({(row.k, row.v) for row in rows})"
    )]
    #[case::a_generator_of_tuples(
        "{k: v for k, v in ((row.k, row.v) for row in rows)}",
        "{row.k: row.v for row in rows}"
    )]
    fn a_dict_call_keeps_the_values_each_pair_supplies(
        #[case] expression: &str,
        #[case] expected: &str,
    ) {
        let source = parse(&format!("x = {expression}\n"));
        let edits = SimplifyComprehensions.apply(&source).concat();
        assert_eq!(applied_text(&source, edits), format!("x = {expected}\n"));
    }
}
