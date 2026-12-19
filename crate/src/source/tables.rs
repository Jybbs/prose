//! The tables a source builds on first read, the binding table a
//! reparse carries across, moved through the weave's `SourceMap` to
//! the positions the new text carries, and the padding walk a splice
//! rebuilds over the statements it reparsed alone.

use std::{
    borrow::{Borrow, Cow},
    sync::OnceLock,
};

use ruff_diagnostics::{Edit, SourceMap};
use ruff_text_size::{Ranged, TextRange};
use rustc_hash::FxHashSet;

use super::{
    Source,
    trace::{self, Outcome},
};
use crate::{
    primitives::{
        binding::BindingAnalysis,
        edit::forward_range,
        padding::Stranding,
        range::overlaps,
        reserve::{Carry, Columns, Reservations, Weave},
    },
    rules::{
        RuleId,
        align_colons::AlignColons,
        alphabetize_siblings::lookup_dicts,
        expand_docstrings::ExpandDocstrings,
        frame_docstrings::FrameDocstrings,
        prefer_fstring::PreferFstring,
        reflow_calls::{ReflowCalls, Seating},
        stack_method_chains::StackMethodChains,
        wrap_docstrings::{Rewrap, WrapDocstrings},
    },
};

/// The label each table reports its builds and carries under.
const BINDINGS: &str = "bindings";
const CHAINS: &str = "chains";
const COLUMNS: &str = "columns";
const DICT_COLONS: &str = "dict-colons";
const EXPANDED: &str = "expanded";
const FRAMED: &str = "framed";
const FSTRINGS: &str = "fstrings";
const REWRAPS: &str = "rewraps";
const SEATING: &str = "seating";
const SHED_SUPER: &str = "shed-super";
const SIMPLIFIED: &str = "simplified";
const SPANNING: &str = "spanning";
const STRANDED: &str = "stranded";

impl Source {
    /// Panics where the binding table a reparse carried into this
    /// source differs from the one a fresh read builds, naming `site`
    /// in the message, and returns whether it held one to compare.
    #[cfg(test)]
    pub(crate) fn assert_carried_bindings_are_fresh(&self, site: &str) -> bool {
        self.binding_analysis.get().is_some_and(|carried| {
            let fresh = BindingAnalysis::new(self.ast());
            assert_fresh(&**carried, &fresh, site, "binding table carried", "carried");
            true
        })
    }

    /// Panics where the column table a splice carried into this source
    /// completes to one differing from a fresh build, naming `site` in
    /// the message, and returns whether it held one to compare.
    #[cfg(test)]
    pub(crate) fn assert_carried_columns_are_fresh(&self, site: &str) -> bool {
        self.columns_carry.get().is_some_and(|carry| {
            let completed = carry.0.completed(self, &carry.1);
            let fresh = carry.0.columns(self);
            assert_fresh(&completed, &fresh, site, "column table carried", "carried");
            true
        })
    }

    /// Panics where the padding walk a splice rebuilt into this source
    /// differs from the one a fresh read builds, naming `site` in the
    /// message, and returns whether it held one to compare.
    #[cfg(test)]
    pub(crate) fn assert_rebuilt_padding_is_fresh(&self, site: &str) -> bool {
        self.stranded_padding.get().is_some_and(|rebuilt| {
            let fresh = rebuilt.0.edits(self);
            assert_fresh(&rebuilt.1, &fresh, site, "padding walk rebuilt", "rebuilt");
            true
        })
    }

    /// Returns the binding-analysis table, built on the first read
    /// where the reparse before it carried none.
    pub fn binding_analysis(&self) -> &BindingAnalysis {
        self.binding_analysis.get_or_init(|| {
            trace::built(BINDINGS);
            Box::new(BindingAnalysis::new(self.ast()))
        })
    }

    /// Returns where the walk `reflow_calls` runs over this source seats
    /// each call it relocates and which interpolations it leaves for
    /// `prefer-fstring`, walking the tree on the first read. A reparse
    /// drops the walk, so the source it builds walks again.
    /// `reflow-collections` and `stack-method-chains` read the one walk
    /// back, whereas a read carrying other settings walks for itself.
    pub(crate) fn call_seating(&self, reflow_calls: &ReflowCalls) -> Cow<'_, Seating> {
        keyed(&self.call_seating, SEATING, reflow_calls, |reflow_calls| {
            reflow_calls.seating(self)
        })
    }

    /// True where the call seating `reflow_calls` reads, already walked
    /// over this source, measured some callee from its rejoined form.
    pub(crate) fn holds_written_call_seating(&self, reflow_calls: &ReflowCalls) -> bool {
        self.call_seating
            .get()
            .is_some_and(|held| held.0 == *reflow_calls && held.1.has_written())
    }

    /// What a splice over this source carries of the column table
    /// `previous` holds into the source it produces, per
    /// [`Reservations::carry`], `None` where the slot is empty or the
    /// reservation declines the carry.
    pub(crate) fn carry_columns(
        &self,
        previous: OnceLock<Box<(Reservations, Columns)>>,
        weave: &Weave,
    ) -> Option<Box<(Reservations, Carry)>> {
        previous.into_inner().and_then(|table| {
            let (reservations, columns) = *table;
            reservations
                .carry(self, &columns, weave)
                .map(|carry| Box::new((reservations, carry)))
        })
    }

    /// Returns the groups `chains` breaks over this source, walking the
    /// tree on the first read. A reparse drops the walk, so the source
    /// it builds walks again. The rule and `line-overflow` read the one
    /// walk back, whereas a read carrying other settings walks for
    /// itself.
    pub(crate) fn chain_breaks(&self, chains: &StackMethodChains) -> Cow<'_, [Vec<Edit>]> {
        keyed(&self.chain_breaks, CHAINS, chains, |chains| {
            chains.breaks(self)
        })
    }

    /// Returns the columns `reservations` shifts each aligned value to,
    /// completing the table a splice carried in where it holds one for
    /// this reservation and walking the tree otherwise, on the first
    /// read. Every rule of a run measures against the same reservation
    /// and reads the walk back, whereas a read carrying a different one
    /// walks for itself.
    pub(crate) fn columns(&self, reservations: &Reservations) -> Cow<'_, Columns> {
        keyed(&self.columns, COLUMNS, reservations, |reservations| {
            self.columns_carry
                .get()
                .filter(|carry| carry.0 == *reservations)
                .map_or_else(
                    || reservations.columns(self),
                    |carry| carry.0.completed(self, &carry.1),
                )
        })
    }

    /// Returns the edits `colons` writes inside this source's dict
    /// literals, per [`AlignColons::dict_padding`], walking the tree on
    /// the first read. A reparse drops the walk, so the source it builds
    /// walks again. Each walk `reflow-calls` runs over the source reads
    /// it back, whereas a read carrying other settings walks for itself.
    pub(crate) fn dict_colon_padding(&self, colons: &AlignColons) -> Cow<'_, [Edit]> {
        keyed(&self.dict_colon_padding, DICT_COLONS, colons, |colons| {
            colons.dict_padding(self)
        })
    }

    /// Returns each multi-line docstring as `wrap` rewrites it over this
    /// source, walking the tree on the first read. A reparse drops the
    /// walk, so the source it builds walks again. The rule and
    /// `line-overflow` read the one walk back, whereas a read carrying
    /// other settings walks for itself.
    pub(crate) fn docstring_rewraps(&self, wrap: WrapDocstrings) -> Cow<'_, [Rewrap]> {
        keyed(&self.docstring_rewraps, REWRAPS, &wrap, |wrap| {
            wrap.rewraps(self)
        })
    }

    /// Returns the groups `expand` writes over this source, walking the
    /// tree on the first read. A reparse drops the walk, so the source
    /// it builds walks again. The rule and `line-overflow` read the one
    /// walk back.
    pub(crate) fn expanded_docstrings(&self, expand: ExpandDocstrings) -> Cow<'_, [Vec<Edit>]> {
        keyed(&self.expanded_docstrings, EXPANDED, &expand, |expand| {
            expand.expanded(self)
        })
    }

    /// Returns the groups `frame` writes over this source, walking the
    /// tree on the first read. A reparse drops the walk, so the source
    /// it builds walks again. The rule and `line-overflow` read the one
    /// walk back.
    pub(crate) fn framed_docstrings(&self, frame: FrameDocstrings) -> Cow<'_, [Vec<Edit>]> {
        keyed(&self.framed_docstrings, FRAMED, &frame, |frame| {
            frame.framed(self)
        })
    }

    /// Returns the edits `fstrings` forecasts over this source, walking
    /// the tree on the first read. A reparse drops the walk, so the
    /// source it builds walks again. Every rule of a run measures
    /// against the same forecast and reads the walk back, whereas a
    /// read carrying a different one walks for itself.
    pub(crate) fn fstring_rewrites(&self, fstrings: PreferFstring) -> Cow<'_, [Edit]> {
        keyed(&self.fstring_rewrites, FSTRINGS, &fstrings, |fstrings| {
            fstrings.forecast(self)
        })
    }

    /// Holds `carry` for the first read of the column table, the
    /// outcome reported under `rule` against whether the source before
    /// the splice held a table at all.
    pub(crate) fn hold_columns_carry(
        &mut self,
        carry: Option<Box<(Reservations, Carry)>>,
        held: bool,
        rule: RuleId,
    ) {
        self.columns_carry = carry.map_or_else(OnceLock::new, OnceLock::from);
        trace::carried(
            rule,
            COLUMNS,
            Outcome::of(true, held, self.columns_carry.get().is_some()),
        );
    }

    /// Returns the logical lines of the pairs spanning rows, reading
    /// them from the candidates through `walk` only on the first call.
    pub(crate) fn hold_spanning_pairs(
        &self,
        walk: impl FnOnce() -> Vec<TextRange>,
    ) -> &[TextRange] {
        built_once(&self.spanning_pairs, SPANNING, walk)
    }

    /// Fills the binding table `bindings` holds where `preserves` says
    /// the splice's edits leave every binding standing, moved through
    /// `map` to the positions this text carries, the outcome reported
    /// under `rule`. A table an edit in `map` leaves nowhere to move,
    /// one of whose offsets that edit replaced, is left for the next
    /// read to rebuild, as are the layout forecasts behind every splice.
    pub(crate) fn inherit(
        &mut self,
        bindings: OnceLock<Box<BindingAnalysis>>,
        map: &SourceMap,
        rule: RuleId,
        preserves: bool,
    ) {
        self.binding_analysis = inherited(rule, BINDINGS, preserves, bindings, |analysis| {
            analysis.forwarded(map)
        });
    }

    /// Returns the ranges of the dict literals in this source whose
    /// every use is a lookup, per [`lookup_dicts`], walking the tree on
    /// the first read.
    pub(crate) fn lookup_dicts(&self) -> &FxHashSet<TextRange> {
        self.lookup_dicts.get_or_init(|| lookup_dicts(self))
    }

    /// Fills the padding walk over this text from the one `previous`
    /// holds, every entry outside `windows` moved through `map` and the
    /// entries inside them walked afresh, `windows` being the spans a
    /// splice reparsed in this text, ascending. The union equals a fresh
    /// walk while no entry outside a window changes. An entry an edit
    /// replaced sits inside a window and drops for the walk there to
    /// re-derive. The slot is left empty where `previous` holds no walk,
    /// the outcome reported under `rule`.
    pub(crate) fn rebuild_stranded_padding(
        &mut self,
        previous: OnceLock<Box<(Stranding, Vec<Edit>)>>,
        map: &SourceMap,
        windows: &[TextRange],
        rule: RuleId,
    ) {
        let held = previous.get().is_some();
        let rebuilt = previous.into_inner().map(|held| {
            let (stranding, edits) = *held;
            let mut carried: Vec<Edit> = edits
                .iter()
                .filter_map(|edit| {
                    let range = forward_range(edit.range(), map)
                        .filter(|range| !overlaps(*range, windows))?;
                    Some(relocated(edit, range))
                })
                .collect();
            carried.extend(stranding.edits_within(self, windows));
            carried.sort_unstable_by_key(Ranged::start);
            Box::new((stranding, carried))
        });
        trace::carried(rule, STRANDED, Outcome::of(true, held, rebuilt.is_some()));
        self.stranded_padding = rebuilt.map_or_else(OnceLock::new, OnceLock::from);
    }

    /// Returns the groups `shed-super-args` emits over this source,
    /// walking the tree through `walk` on the first read. A reparse drops
    /// the groups, so the source it builds walks again. The rule and both
    /// seats of `reflow-parentheses` read the one walk back.
    pub(crate) fn shed_super_args(&self, walk: impl FnOnce() -> Vec<Vec<Edit>>) -> &[Vec<Edit>] {
        built_once(&self.shed_super_args, SHED_SUPER, walk)
    }

    /// Returns the groups `simplify-comprehensions` emits over this
    /// source, walking the tree through `walk` on the first read. A
    /// reparse drops the groups, so the source it builds walks again. The
    /// rule and both seats of `reflow-parentheses` read the one walk back.
    pub(crate) fn simplified_comprehensions(
        &self,
        walk: impl FnOnce() -> Vec<Vec<Edit>>,
    ) -> &[Vec<Edit>] {
        built_once(&self.simplified_comprehensions, SIMPLIFIED, walk)
    }

    /// Returns the ranges either seat of `reflow-parentheses` found
    /// spanning rows, or `None` before the first read. A reparse drops them.
    pub(crate) fn spanning_pairs(&self) -> Option<&[TextRange]> {
        self.spanning_pairs.get().map(Vec::as_slice)
    }

    /// Returns the edits `stranding` emits over this source, walking the
    /// tree on the first read where the reparse before it carried none.
    /// Every rule of a run measures against the same padding rule and
    /// reads the walk back, whereas a read carrying a different one
    /// walks for itself.
    pub(crate) fn stranded_padding(&self, stranding: Stranding) -> Cow<'_, [Edit]> {
        keyed(&self.stranded_padding, STRANDED, &stranding, |stranding| {
            stranding.edits(self)
        })
    }

    /// Takes the binding table out of this source's slot, leaving an
    /// empty slot behind.
    pub(crate) fn take_binding_analysis(&mut self) -> OnceLock<Box<BindingAnalysis>> {
        std::mem::take(&mut self.binding_analysis)
    }
}

/// Panics where `held`, the `subject` a reparse carried into a source,
/// differs from `fresh`, naming `site` in the message and `label` how
/// `held` arrived.
#[cfg(test)]
fn assert_fresh<T: std::fmt::Debug + PartialEq>(
    held: &T,
    fresh: &T,
    site: &str,
    subject: &str,
    label: &str,
) {
    assert!(
        held == fresh,
        "the {subject} into {site} differs from a fresh build:\n{}",
        table_diff(fresh, held, label),
    );
}

/// `slot`'s table moved through `forward` where `rule` leaves it
/// `permitted` to survive, and an empty slot where the rule declines
/// it, `slot` holds none, or the move fails, the outcome reported
/// under `table`.
fn inherited<T>(
    rule: RuleId,
    table: &'static str,
    permitted: bool,
    slot: OnceLock<Box<T>>,
    forward: impl FnOnce(T) -> Option<T>,
) -> OnceLock<Box<T>> {
    let held = slot.get().is_some();
    let moved = slot
        .into_inner()
        .filter(|_| permitted)
        .and_then(|table| forward(*table));
    trace::carried(rule, table, Outcome::of(permitted, held, moved.is_some()));
    moved
        .map(Box::new)
        .map_or_else(OnceLock::new, OnceLock::from)
}

/// What `walk` returns on the first read of `slot`, kept for every read
/// after it and reported under `table`.
fn built_once<'a, T>(
    slot: &'a OnceLock<T>,
    table: &'static str,
    walk: impl FnOnce() -> T,
) -> &'a T {
    slot.get_or_init(|| {
        trace::built(table);
        walk()
    })
}

/// The value `build` derives for `key`, read back from `slot` where it
/// already holds that key's value and built afresh otherwise, the
/// first read filling the slot and each build reported under `table`.
fn keyed<'a, K: Clone + PartialEq, B: ?Sized + ToOwned>(
    slot: &'a OnceLock<Box<(K, B::Owned)>>,
    table: &'static str,
    key: &K,
    build: impl Fn(&K) -> B::Owned,
) -> Cow<'a, B> {
    let build = |key: &K| {
        trace::built(table);
        build(key)
    };
    let held = slot.get_or_init(|| Box::new((key.clone(), build(key))));
    if held.0 == *key {
        Cow::Borrowed(held.1.borrow())
    } else {
        Cow::Owned(build(key))
    }
}

/// `edit` over `range` instead of its own, keeping its shape as an
/// insertion, a deletion, or a replacement.
fn relocated(edit: &Edit, range: TextRange) -> Edit {
    match edit.content() {
        Some(content) if range.is_empty() => Edit::insertion(content.to_owned(), range.start()),
        Some(content) => Edit::range_replacement(content.to_owned(), range),
        None => Edit::range_deletion(range),
    }
}

/// A unified diff of `fresh` against `held`, the message an assertion
/// over a table a reparse moved prints, `label` naming how `held`
/// arrived.
#[cfg(test)]
fn table_diff(fresh: &impl std::fmt::Debug, held: &impl std::fmt::Debug, label: &str) -> String {
    let (fresh, held) = (format!("{fresh:#?}"), format!("{held:#?}"));
    similar::TextDiff::from_lines(fresh.as_str(), held.as_str())
        .unified_diff()
        .header("fresh", label)
        .to_string()
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroUsize;

    use itertools::Itertools;
    use rstest::rstest;
    use ruff_notebook::CellOffsets;
    use ruff_python_ast::PythonVersion;
    use ruff_text_size::TextSize;

    use super::*;
    use crate::{
        config::Config,
        primitives::reserve::{Lazy, Table},
        rules::{
            Rule, line_overflow::LineOverflow, reflow_collections::ReflowCollections,
            shed_super_args::ShedSuperArgs, simplify_comprehensions::SimplifyComprehensions,
        },
        testing::{parse, range, woven},
    };

    /// `source` reparsed over the text `edits` weave into it, the
    /// binding table it built carried forward where `preserves`.
    fn reparsed_with(mut source: Source, edits: Vec<Edit>, preserves: bool) -> Source {
        let (text, map) = woven(source.text(), edits);
        let bindings = source.take_binding_analysis();
        let mut next = source
            .reparse_carrying(text, CellOffsets::default())
            .expect("reparses");
        next.inherit(bindings, &map, RuleId::from("declaring"), preserves);
        next
    }

    /// `source` with every lazily built table filled under the default
    /// configuration.
    fn with_every_table(source: Source) -> Source {
        let config = Config::default();
        source.binding_analysis();
        source.call_seating(&config.call_seating());
        source.chain_breaks(&StackMethodChains::from_config(&config));
        source.columns(&config.equals_reservations());
        source.dict_colon_padding(&AlignColons::from_config(&config));
        source.docstring_rewraps(WrapDocstrings::from_config(&config));
        source.expanded_docstrings(ExpandDocstrings);
        source.framed_docstrings(FrameDocstrings);
        source.hold_spanning_pairs(Vec::new);
        source.shed_super_args(Vec::new);
        source.simplified_comprehensions(Vec::new);
        source.stranded_padding(config.stranded_padding());
        source
    }

    #[rstest]
    #[case::the_rules(|source: &Source| {
        let config = Config::default();
        StackMethodChains::from_config(&config).apply(source);
        WrapDocstrings::from_config(&config).apply(source);
        FrameDocstrings.apply(source);
        ExpandDocstrings.apply(source);
    })]
    #[case::line_overflow(|source: &Source| {
        LineOverflow::from_config(&Config::default()).lint(source);
    })]
    fn each_table_line_overflow_shares_fills_from_every_rule_reading_it(#[case] read: fn(&Source)) {
        let source = parse(
            "def f():\n    \"\"\"Summary.\n\n    Body.\n    \"\"\"\n    return items.filter(first_predicate_argument).map(second_transform_argument).take(third)\n",
        );

        read(&source);

        assert!(source.chain_breaks.get().is_some());
        assert!(source.docstring_rewraps.get().is_some());
        assert!(source.expanded_docstrings.get().is_some());
        assert!(source.framed_docstrings.get().is_some());
    }

    #[rstest]
    #[case::under_docstring_budget(
        "def f():\n    \"\"\"Summary.\n\n    Body.\n    \"\"\"\n    return items.filter(a).map(b)\n"
    )]
    #[case::code_between_docstring_and_code_budgets(
        "def f():\n    \"\"\"Summary.\n\n    Body.\n    \"\"\"\n    return items.filter(first_predicate_argument).map(second_transform_arg)\n"
    )]
    fn line_overflow_leaves_shared_tables_unfilled_when_every_line_fits(#[case] src: &str) {
        let source = parse(src);

        LineOverflow::from_config(&Config::default()).lint(&source);

        assert!(source.chain_breaks.get().is_none());
        assert!(source.docstring_rewraps.get().is_none());
        assert!(source.expanded_docstrings.get().is_none());
        assert!(source.framed_docstrings.get().is_none());
    }

    #[test]
    fn fix_groups_fill_once_from_the_rule_reading_them() {
        let source =
            parse("class A(B):\n    def f(self):\n        return super(A, self).f(dict())\n");

        let shed = ShedSuperArgs.apply(&source);
        let simplified = SimplifyComprehensions.apply(&source);

        assert!(!shed.is_empty());
        assert!(!simplified.is_empty());
        assert_eq!(source.shed_super_args.get(), Some(&shed));
        assert_eq!(source.simplified_comprehensions.get(), Some(&simplified));
        assert_eq!(ShedSuperArgs.apply(&source), shed);
        assert_eq!(SimplifyComprehensions.apply(&source), simplified);
    }

    #[rstest]
    #[case::reflow_collections(|config: &Config, source: &Source| {
        ReflowCollections::from_config(config).apply(source);
    })]
    #[case::stack_method_chains(|config: &Config, source: &Source| {
        StackMethodChains::from_config(config).apply(source);
    })]
    fn call_seating_fills_from_each_rule_reading_it(#[case] read: fn(&Config, &Source)) {
        let config = Config {
            code_line_length: NonZeroUsize::new(60),
            target_version: Some(PythonVersion::PY310),
            ..Config::default()
        };
        let source = parse(
            "label = \"%s: %s\" % (name, [first_value, second_value, third_value, fourth])\nvalue = frob(items.filter(first).map(second).sort(third).take(n))\n",
        );

        read(&config, &source);

        assert!(
            source
                .call_seating
                .get()
                .is_some_and(|held| held.0 == config.call_seating())
        );
    }

    #[test]
    fn columns_holds_the_first_reservation_and_walks_for_any_other() {
        let source = parse("x = 1\nlonger = 2\n");
        let mut disabled = Config::default();
        disabled.rules.align_equals.enabled = false;
        let aligned = Config::default().equals_reservations();
        let unaligned = disabled.equals_reservations();
        let value = TextSize::new(4);
        let written = source.column_of(value);

        let held = source.columns(&aligned).column_in(&source, value);
        assert!(held > written);
        assert_eq!(source.columns(&aligned).column_in(&source, value), held);
        assert_eq!(
            source.columns(&unaligned).column_in(&source, value),
            written
        );
    }

    #[test]
    fn dict_colon_padding_holds_the_align_colons_edits_inside_dicts_alone() {
        let text = "x: int = 1\nlonger: str = 2\nd = {\n    \"a\": {\n        \"b\": 1,\n        \"ccc\": 2,\n    },\n    \"dddd\": 3,\n}\n";
        let source = parse(text);
        let colons = AlignColons::from_config(&Config::default());
        let dict = range(31, 101);

        let padding = source.dict_colon_padding(&colons);

        let every = colons.apply(&source).concat();
        assert!(every.iter().any(|edit| !dict.contains_range(edit.range())));
        assert_eq!(
            padding.to_vec(),
            every
                .into_iter()
                .filter(|edit| dict.contains_range(edit.range()))
                .sorted_by_key(Ranged::start)
                .collect::<Vec<_>>(),
        );
        assert!(source.dict_colon_padding.get().is_some());
    }

    #[rstest]
    #[case::preserving(true)]
    #[case::declining(false)]
    fn inherit_carries_the_binding_table_the_rule_preserves_and_no_forecast(
        #[case] preserves: bool,
    ) {
        let source = with_every_table(parse("import os\nx = 1\nlonger = os\n"));
        let blank = Edit::insertion("\n".to_owned(), TextSize::new(10));

        let next = reparsed_with(source, vec![blank], preserves);

        assert_eq!(next.binding_analysis.get().is_some(), preserves);
        assert!(next.call_seating.get().is_none());
        assert!(next.chain_breaks.get().is_none());
        assert!(next.columns.get().is_none());
        assert!(next.dict_colon_padding.get().is_none());
        assert!(next.docstring_rewraps.get().is_none());
        assert!(next.expanded_docstrings.get().is_none());
        assert!(next.framed_docstrings.get().is_none());
        assert!(next.shed_super_args.get().is_none());
        assert!(next.simplified_comprehensions.get().is_none());
        assert!(next.spanning_pairs.get().is_none());
        assert!(next.stranded_padding.get().is_none());
        assert_eq!(
            next.assert_carried_bindings_are_fresh("the reparsed source"),
            preserves,
        );
    }

    #[test]
    fn inherit_leaves_an_unbuilt_table_unbuilt() {
        let blank = Edit::insertion("\n".to_owned(), TextSize::new(5));

        let next = reparsed_with(parse("x = 1\n"), vec![blank], true);

        assert!(next.binding_analysis.get().is_none());
    }

    #[rstest]
    #[case::a_binding_token("import os\nx = 1\nlonger = 2\n", "sys", 7, 9, false)]
    #[case::a_row_end("a = 1  # c\nbbb = 2\n", "d", 9, 10, true)]
    #[case::a_stranded_gap("x = [ 1 ]\n", "  ", 5, 6, true)]
    fn inherit_leaves_the_table_an_edit_replaced_an_offset_of(
        #[case] text: &str,
        #[case] content: &str,
        #[case] start: u32,
        #[case] end: u32,
        #[case] carried: bool,
    ) {
        let source = parse(text);
        source.binding_analysis();
        let edit = Edit::range_replacement(content.to_owned(), range(start, end));

        let next = reparsed_with(source, vec![edit], true);

        assert_eq!(
            next.assert_carried_bindings_are_fresh("the reparsed source"),
            carried,
        );
    }

    #[test]
    fn lazy_columns_build_the_table_on_the_first_lookup_only() {
        let source = parse("x = 1\nlonger = 2\n");
        let reservations = Config::default().equals_reservations();
        let lazy = Lazy::new(&source, &reservations);
        assert!(source.columns.get().is_none());

        let value = TextSize::new(4);
        let held = lazy.table().column_in(&source, value);

        assert!(source.columns.get().is_some());
        assert_eq!(
            held,
            source.columns(&reservations).column_in(&source, value)
        );
    }
}
