//! Dict-literal reordering. Sorts a dict's keyed entries scalar-valued
//! before collection-valued and alphabetizes within each partition by the
//! key's source slice, a `**` spread bounding each run so no key crosses
//! it, folding nested reorders into each item block and declining when the
//! reassembled dict no longer parses.

use std::borrow::Cow;

use ruff_diagnostics::Edit;
use ruff_python_ast::{DictItem, ExprDict};
use ruff_python_parser::parse_expression;
use ruff_text_size::{Ranged, TextRange, TextSize};

use super::{joined_key, leaves::has_edits_in};
use crate::{
    primitives::{
        comments::has_keep_marker,
        edit::{any_owned, apply_inline_edits},
        effect::value_is_effectful,
        layout::is_layoutable,
        orderer::{
            adjacent_slots, any_sibling_shares_line, assemble_blocks, assemble_separated,
            block_ranges, opens_its_line, permute_runs, reordered_lines_fit,
            swap_relocates_spanning, swap_span_commented,
        },
        range::blocks_span,
        slots::runs_where,
        splice::splice_parses,
    },
    source::Source,
};

/// Composite within-run dict-entry sort key, scalar-valued entries sorting
/// before collection-valued and alphabetizing within each partition by the
/// key's source slice. A keyless `**` spread returns `None`, as does an
/// entry whose value runs code, pinning that entry in its source slot.
pub(super) fn dict_sort_key<'a>(
    source: &'a Source,
    item: &DictItem,
) -> Option<(bool, Cow<'a, str>)> {
    let key = item
        .key
        .as_ref()
        .filter(|_| !value_is_effectful(&item.value))?;
    Some((is_layoutable(&item.value), joined_key(source, key)))
}

/// True where `dict` keeps the order written, under `# prose: keep` or
/// where a use of it reaches past a lookup per [`Source::lookup_dicts`].
pub(super) fn keeps_order(source: &Source, dict: &ExprDict) -> bool {
    has_keep_marker(source, dict) || !source.lookup_dicts().contains(&dict.range())
}

/// True where every contiguous keyed run of `items` already sits in
/// non-decreasing [`dict_sort_key`] order.
fn dict_runs_sorted(source: &Source, items: &[DictItem]) -> bool {
    let mut prev: Option<(bool, Cow<'_, str>)> = None;
    for item in items {
        if item.key.is_none() {
            prev = None;
            continue;
        }
        let Some(key) = dict_sort_key(source, item) else {
            continue;
        };
        if prev.as_ref().is_some_and(|p| &key < p) {
            return false;
        }
        prev = Some(key);
    }
    true
}

/// Rewrites a dict literal's items span. Returns `Some((span, text))`
/// when reordering, partition, or any nested reorder folded from `edits`
/// produces text different from the source slice. Returns `None` for
/// empty dicts, single-item dicts, a dict [`keeps_order`] holds, and
/// any already-canonical case. `edits` are the leaf edits collected
/// from the dict's descendants, folded into each item block. A
/// multi-line dict the sort reorders takes its blank lines from
/// [`partition_divider_slots`], whereas one it leaves in order keeps the
/// gaps its source writes.
pub(super) fn rewrite_dict_text(
    source: &Source,
    d: &ExprDict,
    edits: &[Edit],
    code_width: usize,
) -> Option<(TextRange, String)> {
    if d.len() < 2 {
        return None;
    }
    let has_edits = has_edits_in(edits, d.range());
    if !has_edits && dict_runs_sorted(source, &d.items) {
        return None;
    }
    // A multi-line dict packing entries onto a shared row, or one whose
    // first entry trails the `{` with a comment in the span, holds its
    // source order.
    if dict_holds_as_laid_out(source, &d.items) || keeps_order(source, d) {
        return None;
    }
    let mut order: Vec<usize> = (0..d.len()).collect();
    let permuted = permute_runs(
        &mut order,
        &d.items,
        runs_where(&d.items, |item| item.key.is_some()),
        |item| dict_sort_key(source, item),
    );
    if !permuted && !has_edits {
        return None;
    }
    let multi_line = source.contains_line_break(blocks_span(&d.items));
    let head_shared = multi_line && !opens_its_line(source, d.items[0].start());
    // Widen each item to its value's paren-aware end, so a parenthesized
    // value keeps its closing parens inside the block.
    let item_ranges: Vec<TextRange> = d
        .items
        .iter()
        .map(|item| {
            let value = source.paren_aware_range((&item.value).into(), d.into());
            TextRange::new(item.start(), value.end())
        })
        .collect();
    let expanded =
        (multi_line && !head_shared).then(|| block_ranges(source, &item_ranges, d.range()));
    let blocks = expanded.as_deref().unwrap_or(&item_ranges);
    let span = blocks_span(blocks);
    let block_texts: Vec<_> = blocks
        .iter()
        .map(|&block| apply_inline_edits(source, block, edits))
        .collect();
    if head_shared && swap_relocates_spanning(source, &order, |idx| item_ranges[idx]) {
        return None;
    }
    let assembled = if permuted && multi_line && !head_shared {
        let divider_slots = partition_divider_slots(source, &order, &d.items, &item_ranges);
        let source_last_has_comma = source.trailing_comma(d.range()).is_some();
        let value_ends: Vec<TextSize> = item_ranges.iter().map(Ranged::end).collect();
        assemble_separated(
            source,
            &value_ends,
            blocks,
            &block_texts,
            &order,
            &divider_slots,
            source_last_has_comma,
        )
    } else {
        assemble_blocks(source, blocks, &block_texts, &order, |_| None)
    };
    if !permuted && !any_owned(&block_texts) && assembled == source.slice(span) {
        return None;
    }
    // A head-shared swap whose rows neither fit the budget nor keep their
    // source width holds the dict in source order.
    if head_shared && !reordered_lines_fit(source, span, &assembled, code_width) {
        return None;
    }
    // Decline the reorder when the reassembled dict no longer parses.
    if !splice_parses(source, d.range(), span, &assembled, parse_expression) {
        return None;
    }
    Some((span, assembled))
}

/// True once two or more of `spanning` hold, each saying whether a keyed
/// entry spans lines, which is the count at which a sort that reorders
/// the dict sets a blank line on either side of every such entry.
pub(crate) fn sets_dividers(spanning: impl IntoIterator<Item = bool>) -> bool {
    spanning.into_iter().filter(|&spans| spans).nth(1).is_some()
}

/// Returns the new-order slot indices after which a blank-line divider
/// sits in a dict the sort reorders, one on either side of each keyed
/// entry whose block spans lines. A dict with fewer than two such
/// entries yields none.
fn partition_divider_slots(
    source: &Source,
    order: &[usize],
    items: &[DictItem],
    item_ranges: &[TextRange],
) -> Vec<usize> {
    let spans_lines =
        |i: usize| items[i].key.is_some() && source.contains_line_break(item_ranges[i]);
    if !sets_dividers(order.iter().map(|&i| spans_lines(i))) {
        return Vec::new();
    }
    adjacent_slots(order, |_, a, b| spans_lines(a) || spans_lines(b))
}

/// True where a dict over `items` holds its order as laid out: a
/// multi-line dict packing entries onto a shared row, or one whose
/// first entry trails the `{` on its row with a comment in the span.
pub(super) fn dict_holds_as_laid_out(source: &Source, items: &[DictItem]) -> bool {
    items.len() > 1
        && source.contains_line_break(blocks_span(items))
        && (any_sibling_shares_line(source, items)
            || (!opens_its_line(source, items[0].start()) && swap_span_commented(source, items)))
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;
    use crate::testing::{first_value, parse};

    #[rstest]
    #[case::string_literal("x = {\"a\": \"lit\"}\n", false)]
    #[case::implicit_concatenation("x = {\"a\": (\n    \"one \"\n    \"two\"\n)}\n", false)]
    #[case::subscript("x = {\"a\": data[k]}\n", false)]
    #[case::dict("x = {\"a\": {\"b\": 1}}\n", true)]
    #[case::list("x = {\"a\": [1, 2]}\n", true)]
    #[case::set("x = {\"a\": {1, 2}}\n", true)]
    #[case::tuple("x = {\"a\": (1, 2)}\n", true)]
    fn dict_sort_key_partitions_on_the_value_ast_kind(#[case] src: &str, #[case] collection: bool) {
        let source = parse(src);
        let dict = first_value(&source).as_dict_expr().expect("dict value");
        assert_eq!(
            dict_sort_key(&source, &dict.items[0]),
            Some((collection, Cow::Borrowed("\"a\""))),
        );
    }

    #[rstest]
    fn dict_sort_key_pins_an_entry_whose_value_runs_code(
        #[values(
            "x = {\"a\": load()}\n",
            "x = {\"a\": [i for i in y]}\n",
            "x = {\"a\": [make()]}\n"
        )]
        src: &str,
    ) {
        let source = parse(src);
        let dict = first_value(&source).as_dict_expr().expect("dict value");
        assert!(dict_sort_key(&source, &dict.items[0]).is_none());
    }

    #[test]
    fn dict_sort_key_returns_none_for_a_spread_entry() {
        let source = parse("x = {**base, \"a\": 1}\n");
        let dict = first_value(&source).as_dict_expr().expect("dict value");
        assert!(dict_sort_key(&source, &dict.items[0]).is_none());
        assert!(dict_sort_key(&source, &dict.items[1]).is_some());
    }
}
