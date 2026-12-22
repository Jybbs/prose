//! Reflows a redundant grouping parenthesis pair against the line
//! budget, the pair whose removal leaves both the parse and the
//! grouping a reader sees unchanged, so a precedence pair, a generator,
//! a walrus binding, a one-element tuple, and a pair holding one
//! boolean operator inside a chain at the other all survive. A wrapped
//! pair folds onto one line when the bare form fits, one holding an
//! over-budget operator chain or conditional expression breaks across
//! rows one operand per row, and one whose interior breaks sit inside a
//! bracket of its own sheds in place. A pair holding the whole value
//! of a `return` or an assignment that is one bracketed construct
//! landing across rows comes off, that construct opening on the
//! statement's row, unless that row then runs past the budget or the
//! construct's rows cannot hang from the statement's indent. An
//! over-budget boolean chain or conditional forming a test, a `return`
//! value, an assignment value, or the last element of a bare tuple
//! standing as one gains a pair the break adds. Each row is measured as
//! the later rules shortening it leave it.
//! `plan` finds the pairs, `chain` divides an interior into operands,
//! `measure` answers whether each direction fits, and `render` builds
//! the broken text.

use std::{
    borrow::Cow,
    cell::{OnceCell, RefCell},
    mem,
};

use ruff_diagnostics::{Edit, SourceMap};
use ruff_text_size::{Ranged, TextLen, TextRange, TextSize};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::{
    config::Config,
    pipeline::prepared_groups,
    primitives::{
        call_keywords::{CallTargets, module_call_params},
        edit::{insert_edit, singleton_groups},
        fracture::outermost,
        one_row, padding,
        range::{blocks_span, overlaps},
        reseat::push_reseat_edits,
        reserve,
        slots::{item_covering, slot_holding},
    },
    rules::{
        Rule, RuleId, align_equals::AlignEquals, prefer_fstring::PreferFstring,
        reflow_calls::ReflowCalls, reflow_collections::ReflowCollections,
        shed_super_args::ShedSuperArgs, simplify_comprehensions::SimplifyComprehensions,
        stack_method_chains::StackMethodChains,
    },
    source::Source,
};

mod chain;
mod flush;
mod measure;
mod plan;
mod render;

use plan::{Candidate, candidates, candidates_within, outermost_calls, spanning_lines};

/// The two seats a [`ReflowParentheses`] judges for. The first keeps
/// every decision the source settles, and the second, behind the rules
/// that print a pair's interior, opens a pair still standing across rows.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Seat {
    First,
    Second,
}

#[derive(Debug)]
pub(crate) struct ReflowParentheses {
    code_line_length: usize,
    fstrings: PreferFstring,
    one_row: one_row::Settings<'static>,
    reflows_calls: bool,
    reservations: reserve::Reservations,
    seat: Seat,
    sheds_super_args: bool,
    simplifies_comprehensions: bool,
    stranding: padding::Stranding,
}

/// The seat of `reflow-parentheses` behind `stack-adjacent-strings`,
/// which judges each pair still standing across rows once the layout
/// rules have printed its interior, then prints that interior again
/// through `stack-method-chains`, `reflow-calls`, and
/// `reflow-collections` from the column the pair's decision leaves it
/// at, and stacks each chain outside those pairs the layout rules left
/// for it.
#[derive(Debug)]
pub(crate) struct ReflowSpanningParentheses {
    chains: Option<StackMethodChains>,
    layout: Vec<Box<dyn Rule>>,
    padding: Option<AlignEquals>,
    pairs: ReflowParentheses,
    pairs_enabled: bool,
}

impl ReflowSpanningParentheses {
    pub(crate) const MESSAGE: &'static str =
        "open a grouping pair standing across rows onto the row of its statement";

    pub(crate) const PRESERVES_BINDINGS: bool = false;

    pub(crate) const PRESERVES_TREE: bool = true;

    pub(crate) fn from_config(config: &Config) -> Self {
        let rules = &config.rules;
        let mut layout: Vec<Box<dyn Rule>> = Vec::new();
        if rules.stack_method_chains.enabled {
            layout.push(Box::new(StackMethodChains::from_config(config)));
        }
        if rules.reflow_calls.enabled {
            layout.push(Box::new(ReflowCalls::from_config(config)));
        }
        if rules.reflow_collections.enabled {
            layout.push(Box::new(ReflowCollections::from_config(config)));
        }
        Self {
            chains: rules
                .stack_method_chains
                .enabled
                .then(|| StackMethodChains::from_config(config)),
            layout,
            padding: rules
                .align_equals
                .enabled
                .then(|| AlignEquals::from_config(config)),
            pairs: ReflowParentheses {
                seat: Seat::Second,
                ..ReflowParentheses::from_config(config)
            },
            pairs_enabled: rules.reflow_parentheses.enabled,
        }
    }

    /// The seat with no layout rule behind it, opening each pair and
    /// leaving its text as the hang writes it.
    #[cfg(test)]
    fn opening(config: &Config) -> Self {
        Self {
            chains: None,
            layout: Vec::new(),
            ..Self::from_config(config)
        }
    }

    /// Every group of `groups` printed as [`printed`](Self::printed)
    /// prints one, with the groups landing together and each layout rule
    /// reading the buffer once, `None` where the groups overlap or a
    /// landing does not parse, which leaves each group to `printed`.
    fn printed_together(
        &self,
        source: &Source,
        mut groups: Vec<Vec<Edit>>,
    ) -> Option<Vec<Vec<Edit>>> {
        let span_of = |group: &[Edit]| group.iter().map(Edit::range).reduce(TextRange::cover);
        groups.sort_by_key(|group| span_of(group).map(TextRange::start));
        let spans: Vec<TextRange> = groups.iter().filter_map(|group| span_of(group)).collect();
        if spans.len() != groups.len()
            || spans.windows(2).any(|pair| pair[0].end() > pair[1].start())
        {
            return None;
        }
        let mut landed = source.edited(groups.iter().flatten().cloned().collect())?;
        let mut shift = 0isize;
        let mut regions: Vec<TextRange> = Vec::with_capacity(spans.len());
        for (span, group) in spans.iter().zip(&groups) {
            let grown: isize = group.iter().map(delta).sum();
            let start =
                TextSize::try_from(span.start().to_usize().saturating_add_signed(shift)).ok()?;
            regions.push(TextRange::at(start, resized(span.len(), grown)));
            shift += grown;
        }
        let region_of = |regions: &[TextRange], edit: &Edit| {
            let at = regions
                .partition_point(|region| region.start() <= edit.start())
                .checked_sub(1)?;
            regions[at].contains_range(edit.range()).then_some(at)
        };
        for rule in &self.layout {
            let kept = outermost(
                prepared_groups(&**rule, &landed)
                    .into_iter()
                    .filter(|edits| {
                        edits
                            .first()
                            .and_then(|first| region_of(&regions, first))
                            .is_some_and(|at| {
                                edits
                                    .iter()
                                    .all(|edit| region_of(&regions, edit) == Some(at))
                            })
                    })
                    .flatten()
                    .collect(),
            );
            if kept.is_empty() {
                continue;
            }
            let mut grown = vec![0isize; regions.len()];
            for edit in &kept {
                grown[region_of(&regions, edit)?] += delta(edit);
            }
            landed = landed.edited(kept)?;
            let mut shift = 0isize;
            for (region, grown) in regions.iter_mut().zip(grown) {
                let start =
                    TextSize::try_from(region.start().to_usize().saturating_add_signed(shift))
                        .ok()?;
                *region = TextRange::at(start, resized(region.len(), grown));
                shift += grown;
            }
        }
        Some(
            spans
                .into_iter()
                .zip(regions)
                .map(|(span, region)| {
                    vec![Edit::range_replacement(
                        landed.slice(region).to_owned(),
                        span,
                    )]
                })
                .collect(),
        )
    }

    /// The groups of `pairs` the pair rule files again over `source` once
    /// `align-equals` has padded it, matched by the row each opens on, so
    /// a pair the next trip reads at its padded width and keeps stays.
    fn held_as_padded(&self, source: &Source, pairs: Vec<Vec<Edit>>) -> Vec<Vec<Edit>> {
        let Some(padding) = self.padding.as_ref().filter(|_| !pairs.is_empty()) else {
            return pairs;
        };
        let padded = outermost(
            prepared_groups(padding, source)
                .into_iter()
                .flatten()
                .collect(),
        );
        if padded.is_empty() {
            return pairs;
        }
        let pair_lines = merged_ranges(
            pairs
                .iter()
                .filter_map(|group| group.iter().map(Edit::range).reduce(TextRange::cover))
                .map(|span| {
                    TextRange::new(
                        source.logical_line_start(span.start()).start(),
                        source.logical_line_tail(span.end()).end(),
                    )
                })
                .collect(),
        );
        if !padded
            .iter()
            .any(|edit| overlaps(edit.range(), &pair_lines))
        {
            return pairs;
        }
        let Some(landed) = source.edited(padded) else {
            return pairs;
        };
        let padded = prepared_groups(&self.pairs, &landed);
        let kept: FxHashSet<_> = group_rows(landed.text(), &padded).into_iter().collect();
        let rows = group_rows(source.text(), &pairs);
        pairs
            .into_iter()
            .zip(rows)
            .filter_map(|(group, row)| kept.contains(&row).then_some(group))
            .collect()
    }

    /// `group`, the edits of one pair's decisions, with the text it lands
    /// as laid out again by each layout rule over the rows it covers,
    /// every edit of theirs inside that text taken in turn, as one
    /// replacement of the range the group spans.
    fn printed(&self, source: &Source, group: Vec<Edit>) -> Vec<Edit> {
        let span = group
            .iter()
            .map(Edit::range)
            .reduce(TextRange::cover)
            .unwrap_or_default();
        let Some(mut landed) = source.edited(group.clone()) else {
            return group;
        };
        let mut region = TextRange::at(
            span.start(),
            resized(span.len(), group.iter().map(delta).sum()),
        );
        for rule in &self.layout {
            let kept = outermost(
                prepared_groups(&**rule, &landed)
                    .into_iter()
                    .filter(|edits| edits.iter().all(|edit| region.contains_range(edit.range())))
                    .flatten()
                    .collect(),
            );
            if kept.is_empty() {
                continue;
            }
            let grown: isize = kept.iter().map(delta).sum();
            let Some(next) = landed.edited(kept) else {
                continue;
            };
            region = TextRange::at(region.start(), resized(region.len(), grown));
            landed = next;
        }
        vec![Edit::range_replacement(
            landed.slice(region).to_owned(),
            span,
        )]
    }
}

/// Counts the line feeds ahead of each group's first edit in one
/// forward pass over `text`, leaving an empty group without a row. A
/// lone carriage return starts no row.
fn group_rows(text: &str, groups: &[Vec<Edit>]) -> Vec<Option<usize>> {
    let mut starts: Vec<_> = groups
        .iter()
        .enumerate()
        .filter_map(|(i, group)| group.first().map(|edit| (edit.start(), i)))
        .collect();
    starts.sort_unstable();
    let mut feeds = text.match_indices('\n').peekable();
    let mut rows = vec![None; groups.len()];
    let mut row = 0;
    for (start, i) in starts {
        while feeds.next_if(|&(at, _)| at < start.to_usize()).is_some() {
            row += 1;
        }
        rows[i] = Some(row);
    }
    rows
}

impl Rule for ReflowSpanningParentheses {
    fn reports_as_written(&self) -> bool {
        false
    }

    fn apply(&self, source: &Source) -> Vec<Vec<Edit>> {
        if !self.pairs_enabled {
            return Vec::new();
        }
        let pairs = self.held_as_padded(source, prepared_groups(&self.pairs, source));
        let mut groups = match (!pairs.is_empty())
            .then(|| self.printed_together(source, pairs.clone()))
            .flatten()
        {
            Some(printed) => printed,
            None => pairs
                .into_iter()
                .map(|group| self.printed(source, group))
                .collect(),
        };
        let spans = merged_ranges(groups.iter().flatten().map(Edit::range).collect());
        if let Some(chains) = &self.chains {
            groups.extend(prepared_groups(chains, source).into_iter().filter(|group| {
                let breaks = |edit: &Edit| edit.content().is_some_and(|text| text.contains('\n'));
                group.iter().any(breaks)
                    && group.iter().all(|edit| {
                        let at = spans.partition_point(|span| span.end() < edit.start());
                        spans
                            .get(at)
                            .is_none_or(|span| span.intersect(edit.range()).is_none())
                    })
            }));
        }
        groups
    }

    fn id(&self) -> RuleId {
        Self::SLUG
    }
}

impl ReflowParentheses {
    pub(crate) const MESSAGE: &'static str =
        "remove a redundant grouping parenthesis pair, or break one that runs past the line budget";

    pub(crate) const PRESERVES_BINDINGS: bool = true;

    pub(crate) const PRESERVES_TREE: bool = true;

    pub(crate) fn from_config(config: &Config) -> Self {
        Self {
            code_line_length: config.code_width(),
            fstrings: config.fstrings(),
            one_row: config.one_row_settings(),
            reflows_calls: config.rules.reflow_calls.enabled,
            reservations: config.equals_reservations(),
            seat: Seat::First,
            sheds_super_args: config.rules.shed_super_args.enabled,
            simplifies_comprehensions: config.rules.simplify_comprehensions.enabled,
            stranding: config.stranded_padding(),
        }
    }

    /// Builds a [`Shedder`] holding no edits yet over `source`,
    /// building each table lazily on first read, `simplified` optionally
    /// seeded with the fix groups `simplify-comprehensions` already
    /// computed, and `landed` the source with those groups applied where
    /// an opened candidate reads through it.
    fn shedder<'a, 'l, 's>(
        &'a self,
        source: &'a Source,
        simplified: Option<Vec<Vec<Edit>>>,
        landed: Option<Landed<'l, 's>>,
    ) -> Shedder<'a, 'l, 's> {
        let simplified = match simplified {
            Some(groups) => OnceCell::from(groups),
            None => OnceCell::new(),
        };
        Shedder {
            breaks: RefCell::default(),
            calls: OnceCell::new(),
            code_line_length: self.code_line_length,
            edits: Vec::new(),
            folds: Vec::new(),
            fstrings: OnceCell::new(),
            in_place: Vec::new(),
            landed,
            opened: Vec::new(),
            padding: OnceCell::new(),
            reservations: reserve::Lazy::new(source, &self.reservations),
            rule: self,
            simplified,
            source,
            targets: OnceCell::new(),
        }
    }

    /// The edits the rules shortening a row after this one land over
    /// `source`, ascending and disjoint, an edit inside another left
    /// out. These are `fstrings`, the f-strings `prefer-fstring`
    /// forecasts, the edits of each fix group `shed-super-args` emits
    /// that no skip directive holds, and the edits of `simplified`,
    /// leaving out each of the latter two that covers a line break.
    fn rewrites(&self, source: &Source, simplified: &[Vec<Edit>], fstrings: &[Edit]) -> Vec<Edit> {
        let shed = if self.sheds_super_args && source.text().contains("super") {
            prepared_groups(&ShedSuperArgs, source)
        } else {
            Vec::new()
        };
        outermost(
            shed.iter()
                .chain(simplified)
                .flatten()
                .filter(|edit| !source.contains_line_break(edit.range()))
                .chain(fstrings)
                .cloned()
                .collect(),
        )
    }
}

impl Rule for ReflowParentheses {
    fn apply(&self, source: &Source) -> Vec<Vec<Edit>> {
        let (candidates, spanning) = match self.seat {
            Seat::First => {
                let candidates = candidates(source);
                let spanning = source.hold_spanning_pairs(|| {
                    candidates
                        .iter()
                        .filter(|candidate| {
                            !candidate.adds() && source.contains_line_break(candidate.pair)
                        })
                        .map(|candidate| {
                            TextRange::new(
                                source.logical_line_start(candidate.pair.start()).start(),
                                source.logical_line_tail(candidate.pair.end()).end(),
                            )
                        })
                        .collect()
                });
                (candidates, spanning)
            }
            Seat::Second => {
                if source.spanning_pairs().is_some_and(<[_]>::is_empty) {
                    return Vec::new();
                }
                let spanning = source.hold_spanning_pairs(|| spanning_lines(source));
                if spanning.is_empty() {
                    return Vec::new();
                }
                let merged = merged_ranges(spanning.to_vec());
                (candidates_within(source, &merged), spanning)
            }
        };
        if candidates.is_empty() {
            return Vec::new();
        }
        let may_open = self.simplifies_comprehensions
            && candidates.iter().any(|candidate| {
                candidate.value && candidate.sheds && source.contains_line_break(candidate.pair)
            });
        let simplified = may_open.then(|| prepared_groups(&SimplifyComprehensions, source));
        let needs_landed = simplified.as_ref().is_some_and(|groups| {
            !groups.is_empty()
                && candidates.iter().any(|candidate| {
                    candidate.value
                        && candidate.sheds
                        && source.contains_line_break(candidate.pair)
                        && groups
                            .iter()
                            .any(|group| candidate.expr.range().contains_range(blocks_span(group)))
                })
        });
        let run = |simplified: Option<Vec<Vec<Edit>>>, landed: Option<Landed<'_, '_>>| {
            let mut shedder = self.shedder(source, simplified, landed);
            shedder.shed(&candidates);
            let edits = outermost(mem::take(&mut shedder.edits));
            match self.seat {
                Seat::First => opened_grouped(&shedder.opened, edits),
                Seat::Second => lines_grouped(spanning, edits),
            }
        };
        if !needs_landed {
            return run(simplified, None);
        }
        let Some((text, map)) = simplified
            .as_ref()
            .and_then(|groups| source.editing(groups.iter().flatten().cloned().collect()))
        else {
            return run(simplified, None);
        };
        let landing = plan::candidates(&text);
        let landed_shedder = self.shedder(&text, Some(Vec::new()), None);
        run(
            simplified,
            Some(Landed {
                candidates: &landing,
                map: &map,
                shedder: &landed_shedder,
            }),
        )
    }

    fn id(&self) -> RuleId {
        Self::SLUG
    }
}

/// How many bytes `edit` adds to the text it replaces.
fn delta(edit: &Edit) -> isize {
    edit.content().unwrap_or_default().text_len().to_usize() as isize
        - edit.range().len().to_usize() as isize
}

/// `len` grown by `grown` bytes, or `len` where the result leaves the
/// offset range.
fn resized(len: TextSize, grown: isize) -> TextSize {
    TextSize::try_from(len.to_usize().saturating_add_signed(grown)).unwrap_or(len)
}

/// Ascending disjoint spans merging every overlapping or touching range
/// in `ranges`.
fn merged_ranges(ranges: Vec<TextRange>) -> Vec<TextRange> {
    let mut merged: Vec<TextRange> = Vec::new();
    for line in outermost(ranges) {
        match merged.last_mut() {
            Some(last) if last.end() >= line.start() => *last = last.cover(line),
            _ => merged.push(line),
        }
    }
    merged
}

/// `edits` filed into one group per merged range of `lines` that holds
/// them, an edit outside every range dropped.
fn lines_grouped(lines: &[TextRange], edits: Vec<Edit>) -> Vec<Vec<Edit>> {
    let merged = merged_ranges(lines.to_vec());
    let mut groups = vec![Vec::new(); merged.len()];
    for edit in edits {
        if let Some(at) = slot_holding(&merged, edit.start())
            && merged[at].contains_range(edit.range())
        {
            groups[at].push(edit);
        }
    }
    groups.retain(|group| !group.is_empty());
    groups
}

/// `edits` filed into one group per merged range of `opened` that holds
/// them and one group per edit outside every range, ascending.
fn opened_grouped(opened: &[TextRange], edits: Vec<Edit>) -> Vec<Vec<Edit>> {
    let pairs = outermost(opened.to_vec());
    let (bound, free): (Vec<Edit>, Vec<Edit>) = edits
        .into_iter()
        .partition(|edit| item_covering(&pairs, edit.range()).is_some());
    let mut groups = lines_grouped(opened, bound);
    groups.extend(singleton_groups(free));
    groups.sort_by_key(|group| group[0].start());
    groups
}

/// Turns a candidate list into edits, walking it in source order so each
/// budget test reads the columns the preceding edits produce. `calls`
/// holds the outermost call ranges `reflow-calls` explodes where their
/// row overflows, empty where that rule is off. `padding` is every edit
/// `strip-stranded-padding` emits over the source beside the
/// [`ReflowParentheses::rewrites`] later rules land, and `reservations`
/// the columns `align-equals` shifts each aligned value to, the two
/// tables every measure settles a row through. `one_row` reads the terms
/// the layout rules join a bracketed construct onto one row under,
/// `simplified` the fix groups `simplify-comprehensions` emits, `landed`
/// the module those groups rewrite, `in_place` the removals of every
/// pair shed in place so far, ascending, `opened` each pair opened on its
/// statement's row, whose edits land as one group, and `breaks` holds,
/// for the candidate under test, whether each later pair on its row
/// breaks.
struct Shedder<'a, 'l, 's> {
    breaks: RefCell<FxHashMap<TextRange, bool>>,
    calls: OnceCell<Vec<TextRange>>,
    code_line_length: usize,
    edits: Vec<Edit>,
    folds: Vec<TextRange>,
    fstrings: OnceCell<Cow<'a, [Edit]>>,
    in_place: Vec<Edit>,
    landed: Option<Landed<'l, 's>>,
    opened: Vec<TextRange>,
    padding: OnceCell<Vec<Edit>>,
    reservations: reserve::Lazy<'a>,
    rule: &'a ReflowParentheses,
    simplified: OnceCell<Vec<Vec<Edit>>>,
    source: &'a Source,
    targets: OnceCell<CallTargets<'a>>,
}

/// The module `simplify-comprehensions` rewrites, measured once: its
/// `candidates`, the `map` from the written offsets to its own, and the
/// `shedder` built over it.
#[derive(Clone, Copy)]
struct Landed<'l, 's> {
    candidates: &'l [Candidate<'s>],
    map: &'l SourceMap,
    shedder: &'l Shedder<'s, 'static, 'static>,
}

impl Shedder<'_, '_, '_> {
    /// The outermost call ranges `reflow-calls` explodes on overflowing
    /// rows, walked lazily on the first read past `code_line_length`.
    pub(super) fn calls(&self) -> &[TextRange] {
        self.calls.get_or_init(|| {
            if self.rule.reflows_calls {
                outermost_calls(self.source)
            } else {
                Vec::new()
            }
        })
    }

    /// Forecast `prefer-fstring` rewrites over `self.source`, read once.
    fn fstrings(&self) -> &[Edit] {
        self.fstrings
            .get_or_init(|| self.source.fstring_rewrites(self.rule.fstrings))
    }

    /// The one-row layout settings bound to this module's call targets
    /// and forecast f-string rewrites.
    pub(super) fn one_row(&self) -> one_row::Settings<'_> {
        let targets = self.targets.get_or_init(|| module_call_params(self.source));
        self.rule
            .one_row
            .against(targets)
            .forecasting(self.fstrings())
    }

    /// The merged padding and rewrite table over `self.source`, built on
    /// the first width check that reads it.
    pub(super) fn padding(&self) -> &[Edit] {
        self.padding.get_or_init(|| {
            let stranded = self.source.stranded_padding(self.rule.stranding);
            let rewrites = self
                .rule
                .rewrites(self.source, self.simplified(), self.fstrings());
            padding::beside(&stranded, &rewrites).into_owned()
        })
    }

    /// Fix groups emitted by `simplify-comprehensions`, built once.
    pub(super) fn simplified(&self) -> &[Vec<Edit>] {
        self.simplified.get_or_init(|| {
            if self.rule.simplifies_comprehensions {
                prepared_groups(&SimplifyComprehensions, self.source)
            } else {
                Vec::new()
            }
        })
    }

    /// Emits the edits for every candidate, folding a wrapped pair whose
    /// joined line fits the budget. Inside an open fold, every pair
    /// drops its inner layers and only a pair the rule sheds loses its
    /// outer layer. A kept pair across rows drops its inner layers
    /// outside a fold as well. A pair whose joined line overflows breaks
    /// across rows where it holds an operator chain or a conditional
    /// expression. Otherwise a pair the source wrote sheds in place where
    /// an enclosing bracket holds its breaks, re-seating the rows its
    /// parens moved. Where none does, a pair holding the whole value of a
    /// `return` or an assignment that is one bracketed construct landing
    /// across rows opens that bracket on the statement's row, and any
    /// other pair holds, whereas a pair the break adds earns nothing.
    fn shed(&mut self, candidates: &[Candidate]) {
        for candidate in candidates {
            let pair = candidate.pair;
            self.breaks.get_mut().clear();
            self.folds.retain(|fold| fold.contains_range(pair));
            if !self.folds.is_empty() {
                for removal in candidate.collapsed_removals(self.source) {
                    insert_edit(&mut self.edits, removal);
                }
                continue;
            }
            if self.may_break(candidate, candidates)
                && self.overflows(candidate, candidates)
                && self.push_break_edits(candidate, candidates)
            {
                continue;
            }
            let spans = self.source.contains_line_break(pair);
            if !candidate.sheds {
                if spans && let Some(layers) = candidate.inner_layer_removals(self.source) {
                    for layer in layers {
                        insert_edit(&mut self.edits, layer);
                    }
                }
                continue;
            }
            let mut folding = spans;
            let removals = if folding && !self.fits(candidate, candidates) {
                let Some(removals) = self.shed_in_place_edits(candidate) else {
                    self.push_opened_edits(candidate, candidates);
                    continue;
                };
                folding = false;
                for removal in &removals {
                    insert_edit(&mut self.in_place, removal.clone());
                }
                removals
            } else {
                candidate.paren_removals()
            };
            if !folding {
                push_reseat_edits(self.source, &removals, &mut self.edits);
            }
            for removal in removals {
                insert_edit(&mut self.edits, removal);
            }
            if folding {
                self.push_fold_edits(candidate);
                self.folds.push(pair);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        num::NonZeroUsize,
        sync::LazyLock,
        time::{Duration, Instant},
    };

    use rstest::rstest;
    use ruff_python_ast::PythonVersion;

    use super::*;
    use crate::{
        pipeline::Pipeline,
        testing::{applied_text, parse},
    };

    /// The second seat reuses the ranges the first seat found, even
    /// when no pairs span rows.
    #[rstest]
    #[case::none("value = (1)\n", &[])]
    #[case::one("value = (\n    compute(alpha)\n)\n", &[TextRange::new(0.into(), 30.into())])]
    fn the_second_seat_reads_the_pairs_the_first_held(
        #[case] src: &str,
        #[case] held: &[TextRange],
    ) {
        let config = Config::default();
        let first = ReflowParentheses::from_config(&config);
        let second = ReflowSpanningParentheses::from_config(&config).pairs;
        let source = parse(src);

        assert_eq!(source.spanning_pairs(), None);
        first.apply(&source);

        assert_eq!(source.spanning_pairs(), Some(held));
        assert_eq!(
            source.hold_spanning_pairs(|| unreachable!("the first seat found the ranges")),
            held
        );
        assert_eq!(
            second.apply(&source),
            if held.is_empty() {
                Vec::new()
            } else {
                second.apply(&parse(src))
            }
        );
    }

    #[rstest]
    #[case::line_feed("\n", [Some(2), Some(0), None, Some(1), Some(1)])]
    #[case::carriage_return_line_feed("\r\n", [Some(2), Some(0), None, Some(1), Some(1)])]
    #[case::lone_carriage_return("\r", [Some(0), Some(0), None, Some(0), Some(0)])]
    fn padded_pairs_match_by_line_feed_count(
        #[case] newline: &str,
        #[case] rows: [Option<usize>; 5],
    ) {
        let text = format!("α{newline}bc{newline}d{newline}");
        let at = |needle: &str| {
            let start = TextSize::try_from(text.find(needle).expect("needle")).expect("offset");
            Edit::insertion(" ".to_owned(), start)
        };
        let groups = vec![
            vec![at("d")],
            vec![at("α"), at("c")],
            vec![],
            vec![at("c")],
            vec![at("b")],
        ];
        assert_eq!(group_rows(&text, &groups), rows);
    }

    /// Every spanning pair landed beside the others prints as it prints
    /// alone.
    #[rstest]
    #[case::exploded_calls(
        "third = (\n    compute(\n        alpha,\n        beta\n    )\n)\n\n\nfourth = (\n    compute(\n        gamma,\n        delta\n    )\n)\n"
    )]
    #[case::lists(
        "third = (\n    [\n        alpha,\n        beta\n    ]\n)\n\n\nfourth = (\n    [\n        gamma,\n        delta\n    ]\n)\n"
    )]
    fn the_pairs_land_together_as_each_alone(#[case] src: &str) {
        let rule = ReflowSpanningParentheses::from_config(&Config::default());
        let source = parse(src);
        let pairs = prepared_groups(&rule.pairs, &source);
        let mut alone: Vec<Vec<Edit>> = pairs
            .iter()
            .cloned()
            .map(|group| rule.printed(&source, group))
            .collect();
        alone.sort_by_key(|group| group.first().map(Edit::start));

        assert_eq!(rule.printed_together(&source, pairs), Some(alone));
    }

    /// The paired `dict(...)` values the cost test generates.
    const PAIRED_DICT_CALLS: usize = 500;

    /// The time the rule takes over [`PAIRED_DICT_CALLS`] values under the
    /// test profile, 0.24 s measured with one reparse per module, against
    /// 117 s with one reparse per candidate.
    const PAIRED_DICT_CALLS_BOUND: Duration = Duration::from_secs(10);

    /// `src` with every edit the rule emits applied, under the default
    /// configuration with `reflow-calls` set to `reflows_calls`.
    fn applied(src: &str, reflows_calls: bool) -> String {
        configured(src, |config| {
            config.rules.reflow_calls.enabled = reflows_calls
        })
    }

    /// `src` with every edit the rule emits applied, under the default
    /// configuration as `configure` leaves it.
    fn configured(src: &str, configure: impl FnOnce(&mut Config)) -> String {
        let mut config = Config::default();
        configure(&mut config);
        let source = parse(src);
        let edits = outermost(
            ReflowParentheses::from_config(&config)
                .apply(&source)
                .into_iter()
                .chain(ReflowSpanningParentheses::opening(&config).apply(&source))
                .flatten()
                .collect(),
        );
        applied_text(&source, edits)
    }

    /// `value` as the whole value of an assignment, or of a `return`
    /// where `returns` holds, inside a redundant pair whose interior
    /// takes rows of its own.
    fn paired(value: &str, returns: bool) -> String {
        let indent = if returns { "        " } else { "    " };
        let rows = value
            .lines()
            .map(|row| format!("{indent}{row}"))
            .collect::<Vec<_>>()
            .join("\n");
        if returns {
            format!("def f():\n    return (\n{rows}\n    )\n")
        } else {
            format!("value = (\n{rows}\n)\n")
        }
    }

    /// Each width from 30 through 88 beside the default pipeline there,
    /// indexed by whether `reflow-calls` is on, built once for every case.
    static PIPELINES: LazyLock<[Vec<(usize, Pipeline)>; 2]> = LazyLock::new(|| {
        [false, true].map(|reflows_calls| {
            (30..=88)
                .map(|width| {
                    let mut config = Config {
                        code_line_length: NonZeroUsize::new(width),
                        ..Config::default()
                    };
                    config.rules.reflow_calls.enabled = reflows_calls;
                    (width, Pipeline::with_defaults(&config))
                })
                .collect()
        })
    });

    /// Each width from 30 through 88 beside the default pipeline there,
    /// with `reflow-calls` set to `reflows_calls`.
    fn pipelines_at_every_width(
        reflows_calls: bool,
    ) -> impl Iterator<Item = (usize, &'static Pipeline)> {
        PIPELINES[usize::from(reflows_calls)]
            .iter()
            .map(|(width, pipeline)| (*width, pipeline))
    }

    /// Each width from 30 through 88 beside the text one trip of the
    /// default pipeline takes [`paired`] to there, with `reflow-calls` set
    /// to `reflows_calls`, asserting a second trip leaves that text as it
    /// is.
    fn settled_at_every_width(
        value: &str,
        returns: bool,
        reflows_calls: bool,
    ) -> Vec<(usize, String)> {
        pipelines_at_every_width(reflows_calls)
            .map(|(width, pipeline)| {
                let src = paired(value, returns);
                let once = pipeline
                    .format_once(parse(&src))
                    .expect("the first trip formats");
                let twice = pipeline
                    .format_once(parse(once.text()))
                    .expect("the second trip formats");
                assert_eq!(twice.text(), once.text(), "width {width}, from:\n{src}");
                (width, once.text().to_owned())
            })
            .collect()
    }

    #[rstest]
    #[case::flush_column_call(
        "value = (\n    compute(\n        a,\n        b,\n    )\n)\n",
        true,
        "value = compute(\n    a,\n    b,\n)\n"
    )]
    #[case::call_past_the_indented_row(
        "value = (\n    compute_something(alpha_argument, delta_argument, epsilon_argument, gamma_argument_x)\n)\n",
        true,
        "value = compute_something(alpha_argument, delta_argument, epsilon_argument, gamma_argument_x)\n"
    )]
    #[case::fractured_call_with_reflow_calls_off(
        "value = (\n    compute(a,\n        b)\n)\n",
        false,
        "value = compute(a,\n    b)\n"
    )]
    #[case::call_on_a_flush_column_call(
        "value = (\n    factory(\n        alpha,\n        beta,\n    )()\n)\n",
        true,
        "value = factory(\n    alpha,\n    beta,\n)()\n"
    )]
    #[case::call_behind_a_subscript_opener_past_the_indented_row(
        "value = (\n    handlers[lookup(alpha_argument, beta_argument, gamma_argument, delta_argument_xxxxx)]()\n)\n",
        true,
        "value = handlers[lookup(alpha_argument, beta_argument, gamma_argument, delta_argument_xxxxx)]()\n"
    )]
    #[case::call_behind_a_lambda_opener_past_the_indented_row(
        "value = (\n    (lambda: compute(alpha_argument, beta_argument, gamma_argument, delta_argumentxxxx))()\n)\n",
        true,
        "value = (lambda: compute(alpha_argument, beta_argument, gamma_argument, delta_argumentxxxx))()\n"
    )]
    #[case::dict_call_whose_literal_opens_inside_the_budget(
        &format!("value_{0} = (\n    dict(alpha_value=1, beta_value=2, delta_value=3, epsilon_value=4, gamma_value=5, zeta_value=6)\n)\n", "k".repeat(76)),
        true,
        &format!("value_{0} = dict(alpha_value=1, beta_value=2, delta_value=3, epsilon_value=4, gamma_value=5, zeta_value=6)\n", "k".repeat(76))
    )]
    #[case::opened_row_at_the_budget(
        &format!("value_{0} = (\n    loop.call_later(timeout_argument, self._handle_timeout_argument, other_argument_xxxx)\n)\n", "k".repeat(63)),
        true,
        &format!("value_{0} = loop.call_later(timeout_argument, self._handle_timeout_argument, other_argument_xxxx)\n", "k".repeat(63))
    )]
    #[case::pair_past_the_budget_behind_a_call_reflow_calls_explodes(
        "table[resolve(alpha_argument, beta_argument, gamma_argument, delta_argument_xxxxxxxxxxxx)] = (\n    loop.call_later(timeout_argument, self._handle_timeout_argument, other_argument_xxxx)\n)\n",
        true,
        "table[resolve(alpha_argument, beta_argument, gamma_argument, delta_argument_xxxxxxxxxxxx)] = loop.call_later(timeout_argument, self._handle_timeout_argument, other_argument_xxxx)\n"
    )]
    #[case::dict_call_whose_brace_lands_at_the_budget(
        &format!("value_{0} = (\n    dict(alpha_value=1, beta_value=2, delta_value=3, epsilon_value=4, gamma_value=5, zeta_value=6)\n)\n", "k".repeat(78)),
        true,
        &format!("value_{0} = dict(alpha_value=1, beta_value=2, delta_value=3, epsilon_value=4, gamma_value=5, zeta_value=6)\n", "k".repeat(78))
    )]
    fn a_call_landing_across_rows_opens_on_the_assignment_row(
        #[case] src: &str,
        #[case] reflows_calls: bool,
        #[case] expected: &str,
    ) {
        assert_eq!(applied(src, reflows_calls), expected);
    }

    #[rstest]
    #[case::annotated_column_dict(
        "value: dict = (\n    {\n        \"a\": 1,\n        \"b\": 2,\n    }\n)\n",
        "value: dict = {\n    \"a\": 1,\n    \"b\": 2,\n}\n"
    )]
    #[case::augmented_column_list(
        "total += (\n    [\n        first,\n        second,\n    ]\n)\n",
        "total += [\n    first,\n    second,\n]\n"
    )]
    #[case::fractured_dict_past_the_indented_row(
        "value = (\n    {\"alpha_value_name_xxxxxxx\": 1, \"delta_value_name_xxxxxxxx\": 2,\n     \"epsilon_value_name\": 3}\n)\n",
        "value = {\"alpha_value_name_xxxxxxx\": 1, \"delta_value_name_xxxxxxxx\": 2,\n    \"epsilon_value_name\": 3}\n"
    )]
    fn a_collection_landing_across_rows_opens_on_the_assignment_row(
        #[case] src: &str,
        #[case] expected: &str,
    ) {
        assert_eq!(applied(src, true), expected);
    }

    #[rstest]
    #[case::call(
        "def f():\n    return (\n        compute(\n            a,\n            b,\n        )\n    )\n",
        "def f():\n    return compute(\n        a,\n        b,\n    )\n"
    )]
    #[case::column_dict(
        "def f():\n    return (\n        {\n            \"a\": 1,\n            \"b\": 2,\n        }\n    )\n",
        "def f():\n    return {\n        \"a\": 1,\n        \"b\": 2,\n    }\n"
    )]
    #[case::call_flush_against_the_keyword(
        "def f():\n    return(\n        compute(\n            a,\n            b,\n        )\n    )\n",
        "def f():\n    return compute(\n        a,\n        b,\n    )\n"
    )]
    fn a_construct_landing_across_rows_opens_on_the_return_row(
        #[case] src: &str,
        #[case] expected: &str,
    ) {
        assert_eq!(applied(src, true), expected);
    }

    #[rstest]
    #[case::fractured_dict_rejoining_inside(
        &format!("value_{} = (\n    {{\"alpha\": 1,\n     \"delta\": 2}}\n)\n", "k".repeat(60)),
        true
    )]
    #[case::dict_call_rejoining_inside(
        &format!("value_{} = (\n    dict(\n        alpha=1,\n        delta=2\n    )\n)\n", "k".repeat(70)),
        true
    )]
    #[case::dict_call_whose_written_rows_outrun_the_row(
        &format!("value_{} = (\n    dict(\n        alpha_value_name=1,\n        delta_value_name=2,\n        epsilon_value_xxxxxx=3\n    )\n)\n", "k".repeat(70)),
        true
    )]
    #[case::call_without_arguments(&format!("value = (\n    module.{}()\n)\n", "k".repeat(80)), true)]
    #[case::subscript(&format!("value = (\n    table[{}]\n)\n", "k".repeat(84)), true)]
    #[case::if_test_column_dict(
        "if (\n    {\n        \"a\": 1,\n        \"b\": 2,\n    }\n):\n    pass\n",
        true
    )]
    #[case::fitting_dict_under_a_long_target(
        &format!("value_{} = (\n    {{\"a\": 1}}\n)\n", "k".repeat(80)),
        true
    )]
    #[case::one_row_call_with_reflow_calls_off(
        &format!("value_{} = (\n    compute(alpha, beta)\n)\n", "k".repeat(80)),
        false
    )]
    #[case::call_behind_a_subscript_opener(
        "value = (\n    handlers[lookup(\n        alpha,\n        beta,\n    )]()\n)\n",
        true
    )]
    #[case::call_behind_a_lambda_opener(
        "value = (\n    (lambda: compute(\n        alpha,\n        beta,\n    ))()\n)\n",
        true
    )]
    #[case::call_behind_a_list_opener(
        "value = (\n    [compute(\n        a,\n        b,\n    )]\n)\n",
        true
    )]
    #[case::exploded_chain_past_the_budget_with_reflow_calls_off(
        &format!("value_{0} = (\n    compute(alpha).transform_everything_now(\n        beta,\n        gamma,\n    )\n)\n", "k".repeat(50)),
        false
    )]
    #[case::opened_row_one_past_the_budget(
        &format!("value_{0} = (\n    loop.call_later(timeout_argument, self._handle_timeout_argument, other_argument_xxxx)\n)\n", "k".repeat(64)),
        true
    )]
    #[case::dict_call_whose_brace_lands_one_past_the_budget(
        &format!("value_{0} = (\n    dict(alpha_value=1, beta_value=2, delta_value=3, epsilon_value=4, gamma_value=5, zeta_value=6)\n)\n", "k".repeat(79)),
        true
    )]
    fn a_pair_around_any_other_value_holds(#[case] src: &str, #[case] reflows_calls: bool) {
        assert_eq!(applied(src, reflows_calls), src);
    }

    #[rstest]
    #[case::fractured_dict_with_reflow_collections_off(
        "value = (\n    {\"alpha\": 1,\n     \"delta\": 2}\n)\n",
        |config: &mut Config| config.rules.reflow_collections.enabled = false,
        "value = {\"alpha\": 1,\n    \"delta\": 2}\n"
    )]
    #[case::dict_call_with_reflow_collections_off(
        &format!("value_{0} = (\n    dict(\n        alpha=1,\n        delta=2\n    )\n)\n", "k".repeat(60)),
        |config: &mut Config| config.rules.reflow_collections.enabled = false,
        &format!("value_{0} = dict(\n    alpha=1,\n    delta=2\n)\n", "k".repeat(60))
    )]
    #[case::spanning_dict_call_past_the_budget_with_explode_off(
        "value = (\n    dict(\n        alpha_value_long_name=1,\n        delta_value_long_name=2,\n        epsilon_value_name_xxxxx=3\n    )\n)\n",
        |config: &mut Config| config.rules.reflow_collections.explode = false,
        "value = dict(\n    alpha_value_long_name=1,\n    delta_value_long_name=2,\n    epsilon_value_name_xxxxx=3\n)\n"
    )]
    #[case::one_row_call_on_an_expanding_dict_with_reflow_calls_off(
        "value = (\n    {\"alpha\": 1, \"beta\": 2, \"gamma\": 3}.get(key_argument, default_value)\n)\n",
        |config: &mut Config| {
            config.code_line_length = NonZeroUsize::new(40);
            config.rules.reflow_calls.enabled = false;
        },
        "value = {\"alpha\": 1, \"beta\": 2, \"gamma\": 3}.get(key_argument, default_value)\n"
    )]
    #[case::one_row_items_call_on_an_expanding_dict_with_reflow_calls_off(
        "value = (\n    {\"alpha\": 1, \"beta\": 2, \"gamma\": 3, \"delta\": 4}.items()\n)\n",
        |config: &mut Config| {
            config.code_line_length = NonZeroUsize::new(40);
            config.rules.reflow_calls.enabled = false;
        },
        "value = {\"alpha\": 1, \"beta\": 2, \"gamma\": 3, \"delta\": 4}.items()\n"
    )]
    #[case::items_call_on_an_expanding_dict(
        "value = (\n    {\"alpha\": 1, \"beta\": 2, \"gamma\": 3, \"delta\": 4}.items()\n)\n",
        |config: &mut Config| config.code_line_length = NonZeroUsize::new(40),
        "value = {\"alpha\": 1, \"beta\": 2, \"gamma\": 3, \"delta\": 4}.items()\n"
    )]
    #[case::items_call_behind_a_subscript_on_an_expanding_dict(
        "value = (\n    {\"alpha\": 1, \"beta\": 2, \"gamma\": 3, \"delta\": 4}[key].items()\n)\n",
        |config: &mut Config| config.code_line_length = NonZeroUsize::new(40),
        "value = {\"alpha\": 1, \"beta\": 2, \"gamma\": 3, \"delta\": 4}[key].items()\n"
    )]
    #[case::one_row_call_on_a_dict_its_callee_carries_past_the_budget_with_reflow_calls_off(
        "value = (\n    transform_values({\"alpha\": 1, \"beta\": 22})\n)\n",
        |config: &mut Config| {
            config.code_line_length = NonZeroUsize::new(40);
            config.rules.reflow_calls.enabled = false;
        },
        "value = transform_values({\"alpha\": 1, \"beta\": 22})\n"
    )]
    #[case::one_row_call_on_a_dict_past_the_indented_row_with_reflow_calls_off(
        "value = (\n    transform({\"alpha\": 1, \"beta\": 2222})\n)\n",
        |config: &mut Config| {
            config.code_line_length = NonZeroUsize::new(40);
            config.rules.reflow_calls.enabled = false;
        },
        "value = transform({\"alpha\": 1, \"beta\": 2222})\n"
    )]
    #[case::call_on_a_dict_call_of_pairs_past_the_entry_cap(
        "value = (\n    transform(dict([(\"alpha\", 1), (\"beta\", 2), (\"gamma\", 3), (\"delta\", 4)]))\n)\n",
        |config: &mut Config| config.code_line_length = NonZeroUsize::new(62),
        "value = transform(dict([(\"alpha\", 1), (\"beta\", 2), (\"gamma\", 3), (\"delta\", 4)]))\n"
    )]
    #[case::one_row_call_on_a_dict_call_past_the_entry_cap_with_reflow_calls_off(
        "value = (\n    transform(dict(alpha=1, beta=2, gamma=3, delta=4))\n)\n",
        |config: &mut Config| {
            config.code_line_length = NonZeroUsize::new(50);
            config.rules.reflow_calls.enabled = false;
        },
        "value = transform(dict(alpha=1, beta=2, gamma=3, delta=4))\n"
    )]
    #[case::one_row_call_on_a_dict_call_past_the_indented_row_with_reflow_calls_off(
        "value = (\n    transform(dict(alpha_value=1, beta_value=2))\n)\n",
        |config: &mut Config| {
            config.code_line_length = NonZeroUsize::new(40);
            config.rules.reflow_calls.enabled = false;
        },
        "value = transform(dict(alpha_value=1, beta_value=2))\n"
    )]
    #[case::dict_call_on_a_dict_past_the_entry_cap(
        "value = (\n    dict({\"alpha\": 1, \"beta\": 2, \"gamma\": 3, \"delta\": 4})\n)\n",
        |config: &mut Config| config.code_line_length = NonZeroUsize::new(52),
        "value = dict({\"alpha\": 1, \"beta\": 2, \"gamma\": 3, \"delta\": 4})\n"
    )]
    #[case::dict_call_of_pairs_past_the_entry_cap(
        "value = (\n    dict([(\"alpha\", 1), (\"beta\", 2), (\"gamma\", 3), (\"delta\", 4)])\n)\n",
        |config: &mut Config| config.code_line_length = NonZeroUsize::new(52),
        "value = dict([(\"alpha\", 1), (\"beta\", 2), (\"gamma\", 3), (\"delta\", 4)])\n"
    )]
    #[case::one_row_call_on_a_dict_call_inside_the_indented_row_past_the_entry_cap_with_reflow_calls_off(
        "value = (\n    transform(dict(alpha=1, beta=2, gamma=3, delta=4))\n)\n",
        |config: &mut Config| {
            config.code_line_length = NonZeroUsize::new(62);
            config.rules.reflow_calls.enabled = false;
        },
        "value = transform(dict(alpha=1, beta=2, gamma=3, delta=4))\n"
    )]
    #[case::call_on_a_dict_comprehension_call_whose_rewrite_opens_inside_the_budget(
        "value = (\n    dict((key, val.attr) for key, val in some_items_name).get(argument_x, default_value)\n)\n",
        |config: &mut Config| config.code_line_length = NonZeroUsize::new(62),
        "value = dict((key, val.attr) for key, val in some_items_name).get(argument_x, default_value)\n"
    )]
    #[case::spanning_call_on_a_dict_comprehension_call_whose_rewrite_opens_inside_the_budget_with_reflow_calls_off(
        "value = (\n    transform(dict((key, val.attr) for key, val in some_items), second_argument,\n        third)\n)\n",
        |config: &mut Config| {
            config.code_line_length = NonZeroUsize::new(80);
            config.rules.reflow_calls.enabled = false;
        },
        "value = transform(dict((key, val.attr) for key, val in some_items), second_argument,\n    third)\n"
    )]
    #[case::call_on_a_list_call_simplify_comprehensions_collapses(
        "value = (\n    list(item for item in some_items_name).index(argument_x, default_value)\n)\n",
        |config: &mut Config| config.code_line_length = NonZeroUsize::new(32),
        "value = list(item for item in some_items_name).index(argument_x, default_value)\n"
    )]
    #[case::dict_call_on_a_nested_dict_call(
        "value = (\n    dict(alpha_value=dict(beta_value=1, gamma_value=2))\n)\n",
        |config: &mut Config| config.code_line_length = NonZeroUsize::new(54),
        "value = dict(alpha_value=dict(beta_value=1, gamma_value=2))\n"
    )]
    #[case::dict_call_on_a_nested_dict_past_the_entry_cap(
        "value = (\n    dict(alpha_value={\"x\": 1, \"y\": 2, \"z\": 3, \"w\": 4})\n)\n",
        |config: &mut Config| config.code_line_length = NonZeroUsize::new(53),
        "value = dict(alpha_value={\"x\": 1, \"y\": 2, \"z\": 3, \"w\": 4})\n"
    )]
    #[case::spanning_call_on_a_dict_call_measured_at_its_literal(
        "value = (\n    transform(dict(alpha=1, beta=2), second_argument_name,\n        third)\n)\n",
        |config: &mut Config| config.code_line_length = NonZeroUsize::new(65),
        "value = transform(dict(alpha=1, beta=2), second_argument_name, third)\n"
    )]
    #[case::one_row_call_on_a_one_entry_dict_call_past_the_indented_row_with_reflow_calls_off(
        "value = (\n    transform(dict(alpha_value=1), second_argument_name_long)\n)\n",
        |config: &mut Config| {
            config.code_line_length = NonZeroUsize::new(50);
            config.rules.reflow_calls.enabled = false;
        },
        "value = transform(dict(alpha_value=1), second_argument_name_long)\n"
    )]
    #[case::dict_call_behind_an_earlier_pair(
        "first = (alpha)\nvalue = (\n    dict(alpha_value=1, beta_value=2, gamma_value=3)\n)\n",
        |config: &mut Config| config.code_line_length = NonZeroUsize::new(40),
        "first = alpha\nvalue = dict(alpha_value=1, beta_value=2, gamma_value=3)\n"
    )]
    fn a_forecast_reading_each_layout_setting_opens_on_the_assignment_row(
        #[case] src: &str,
        #[case] configure: fn(&mut Config),
        #[case] expected: &str,
    ) {
        assert_eq!(configured(src, configure), expected);
    }

    #[rstest]
    #[case::one_row_dict_call_past_the_budget_with_explode_off(
        "value = (\n    dict(alpha_value_long_name=1, delta_value_long_name=2, epsilon_value_name_xxxxx=3)\n)\n",
        |config: &mut Config| config.rules.reflow_collections.explode = false
    )]
    #[case::call_an_fstring_rewrite_fits_on_the_indented_row(
        "value = (\n    compute_something(alpha_argument, delta_argument, epsilon_argument_xy, \"%s\" % (name_x,))\n)\n",
        |config: &mut Config| config.target_version = Some(PythonVersion::PY310)
    )]
    #[case::one_row_dict_call_with_reflow_collections_off(
        "value = (\n    dict(alpha_value_long_name=1, delta_value_long_name=2, epsilon_value_name_xxxxx=3)\n)\n",
        |config: &mut Config| config.rules.reflow_collections.enabled = false
    )]
    #[case::dict_call_whose_literal_row_outruns_the_budget_with_reflow_collections_off(
        &format!("value_{0} = (\n    dict(\n        alpha=1,\n        delta=2\n    )\n)\n", "k".repeat(70)),
        |config: &mut Config| config.rules.reflow_collections.enabled = false
    )]
    #[case::one_row_call_on_a_dict_with_both_reflow_rules_off(
        "value = (\n    {\"alpha\": 1, \"beta\": 2, \"gamma\": 3}.get(key_argument, default_value)\n)\n",
        |config: &mut Config| {
            config.code_line_length = NonZeroUsize::new(40);
            config.rules.reflow_calls.enabled = false;
            config.rules.reflow_collections.enabled = false;
        }
    )]
    #[case::one_row_call_on_a_dict_inside_the_budget_once_its_rewrite_lands_with_reflow_calls_off(
        "value = (\n    transform({\"alpha\": list(), \"beta\": 2})\n)\n",
        |config: &mut Config| {
            config.code_line_length = NonZeroUsize::new(40);
            config.rules.reflow_calls.enabled = false;
        }
    )]
    #[case::dict_call_whose_first_literal_row_outruns_the_budget_with_reflow_collections_off(
        &format!("value_{0} = (\n    dict(\n        alpha_value_long_name=1,\n        b=2\n    )\n)\n", "k".repeat(60)),
        |config: &mut Config| config.rules.reflow_collections.enabled = false
    )]
    #[case::one_row_call_on_a_dict_inside_the_budget_once_its_padding_strips_with_reflow_calls_off(
        "value = (\n    transform_values( {\"alpha\": 1, \"beta\": 22} )\n)\n",
        |config: &mut Config| {
            config.code_line_length = NonZeroUsize::new(46);
            config.rules.reflow_calls.enabled = false;
        }
    )]
    #[case::one_row_call_on_a_dict_inside_the_budget_once_its_padding_strips(
        "value = (\n    transform_values( {\"alpha\": 1, \"beta\": 22} )\n)\n",
        |config: &mut Config| config.code_line_length = NonZeroUsize::new(46)
    )]
    #[case::call_on_a_dict_call_past_max_args_with_reflow_collections_off(
        "value = (\n    transform(dict(alpha=1, beta=2, gamma=3, delta=4))\n)\n",
        |config: &mut Config| {
            config.code_line_length = NonZeroUsize::new(62);
            config.rules.reflow_collections.enabled = false;
        }
    )]
    #[case::dict_receiver_past_the_budget_with_reflow_collections_off(
        &format!("value_{0} = (\n    {{\"alpha\": 1, \"beta\": 2}}.get(key_argument_long_enough, default_value_long_enough_xxxxxxxxxxxx)\n)\n", "k".repeat(52)),
        |config: &mut Config| config.rules.reflow_collections.enabled = false
    )]
    #[case::spanning_dict_call_of_pairs_inside_the_budget_with_explode_off(
        "value = (\n    dict(\n        [(\"alpha\", 1), (\"beta\", 2), (\"gamma\", 3), (\"delta\", 4)]\n    )\n)\n",
        |config: &mut Config| {
            config.code_line_length = NonZeroUsize::new(54);
            config.rules.reflow_collections.explode = false;
        }
    )]
    #[case::spanning_call_on_a_dict_comprehension_call_past_the_budget_with_reflow_calls_off(
        "value = (\n    transform(dict((key, val.attr) for key, val in some_items), second_argument,\n        third)\n)\n",
        |config: &mut Config| {
            config.code_line_length = NonZeroUsize::new(60);
            config.rules.reflow_calls.enabled = false;
        }
    )]
    #[case::spanning_call_on_a_dict_call_past_the_budget_with_both_reflow_rules_off(
        "value = (\n    transform(dict(alpha=1, beta=2), second_argument_name,\n        third)\n)\n",
        |config: &mut Config| {
            config.code_line_length = NonZeroUsize::new(50);
            config.rules.reflow_calls.enabled = false;
            config.rules.reflow_collections.enabled = false;
        }
    )]
    #[case::items_call_on_a_dict_with_explode_off(
        "value = (\n    {\"alpha\": 1, \"beta\": 2, \"gamma\": 3, \"delta\": 4}.items()\n)\n",
        |config: &mut Config| {
            config.code_line_length = NonZeroUsize::new(40);
            config.rules.reflow_collections.explode = false;
        }
    )]
    #[case::subscript_on_a_call_whose_one_row_form_fits_inside_the_pair(
        "value = (\n    compute(alpha_argument, beta_argument, gamma_argument)[index_value]\n)\n",
        |config: &mut Config| config.code_line_length = NonZeroUsize::new(71)
    )]
    #[case::call_on_a_dict_comprehension_call_past_the_budget(
        "value = (\n    dict((key, val.attr) for key, val in some_items_name).get(argument_x, default_value)\n)\n",
        |config: &mut Config| config.code_line_length = NonZeroUsize::new(55)
    )]
    fn a_forecast_reading_each_layout_setting_holds_the_pair(
        #[case] src: &str,
        #[case] configure: fn(&mut Config),
    ) {
        assert_eq!(configured(src, configure), src);
    }

    #[rstest]
    fn a_forecast_value_opens_wherever_its_opened_row_fits_and_settles_in_one_run(
        #[values(
            "dict(**options_mapping)",
            "dict(base_mapping, alpha_value=1)",
            "dict(zip(key_names_list, value_names_list))",
            "dict(alpha=1, beta=2)",
            "dict(alpha_value=1, beta_value=2, gamma_value=3)",
            "dict(alpha_value=1, beta_value=2, delta_value=3, epsilon_value=4)",
            "dict(alpha_value_long_name=1, delta_value_long_name=2, epsilon_value_name_xxxxx=3)",
            "dict(alpha_value=1, beta_value=2, delta_value=3, epsilon_value=4, gamma_value=5, zeta_value=6)",
            "dict(alpha_value=dict(beta_value=1, gamma_value=2))",
            "dict(alpha_value=dict(beta_value=1, gamma_value=2), delta_value=3)",
            "dict(alpha_value=dict(beta_value=1, gamma_value=2, delta_value=3, epsilon_value=4))",
            "dict(alpha_value={\"x\": 1, \"y\": 2, \"z\": 3, \"w\": 4})",
            "dict(alpha_value={\"x\": 1, \"y\": 2})",
            "dict(alpha_value=[first_item, second_item, third_item])",
            "dict([(\"alpha\", 1), (\"beta\", 2)])",
            "dict([(\"alpha\", 1), (\"beta\", 2), (\"gamma\", 3), (\"delta\", 4)])",
            "dict(((\"alpha\", 1), (\"beta\", 2), (\"gamma\", 3)))",
            "dict({\"alpha\": 1, \"beta\": 2})",
            "dict({\"alpha\": 1, \"beta\": 2, \"gamma\": 3, \"delta\": 4})",
            "dict((key, val.attr) for key, val in some_items_name)",
            "dict((key, val.attr) for key, val in some_items_name).get(argument_x, default_value)",
            "dict({key: val for key, val in some_items_name}).get(argument_x, default_value)",
            "dict((k, v) for k, v in some_items_name).get(argument_x, default_value)",
            "dict([(key, val) for key, val in some_items_name])",
            "dict()",
            "dict(\n    [(\"alpha\", 1), (\"beta\", 2), (\"gamma\", 3), (\"delta\", 4)]\n)",
            "list(item for item in some_items_name)",
            "list(item for item in some_items_name).index(argument_x, default_value)",
            "set(item for item in some_items_name).union(argument_x, default_value)",
            "list([item for item in some_items_name]).index(argument_x, default_value)",
            "list([alpha_value, beta_value, gamma_value])",
            "list((alpha_value, beta_value, gamma_value))",
            "set([alpha_value, beta_value, gamma_value])",
            "set([alpha_value, beta_value, gamma_value]).union(argument_x, default_value)",
            "list([item.attribute for item in some_items_name if item.enabled_flag])",
            "set(item.attribute for item in some_items_name if item.enabled_flag)",
            "sorted(list(item for item in some_items_name))",
            "list()",
            "transform(dict(alpha=1, beta=2))",
            "transform(dict(alpha_value=1, beta_value=2))",
            "transform(dict(alpha_value=1), second_argument_name_long)",
            "transform(dict(alpha=1, beta=2, gamma=3, delta=4))",
            "transform(dict([(\"alpha\", 1), (\"beta\", 2), (\"gamma\", 3), (\"delta\", 4)]))",
            "transform(dict(alpha=1, beta=2), second_argument_name, third_argument)",
            "transform(dict((key, val.attr) for key, val in some_items), second_argument)",
            "transform(list(item for item in some_items_name), second_argument_name)",
            "transform(set([alpha_value, beta_value]), second_argument_name_long)",
            "transform(dict(alpha_value=dict(beta_value=1, gamma_value=2)))",
            "transform(\n    dict(alpha=1, beta=2),\n    second_argument_name,\n)",
            "[dict(alpha=1, beta=2), dict(gamma=3, delta=4)]",
            "{\"alpha\": dict(beta_value=1, gamma_value=2), \"delta\": 3}",
            "{\"alpha\": list(item for item in some_items_name), \"delta\": 3}",
            "{\"alpha\": 1, \"beta\": 2, \"gamma\": 3, \"delta\": 4}.items()",
            "{\"alpha\": 1, \"beta\": 2, \"gamma\": 3, \"delta\": 4}[key_argument]",
            "{\"alpha\": 1, \"beta\": 2, \"gamma\": 3, \"delta\": 4}[key_argument].items()",
            "{\"alpha\": 1, \"beta\": 2, \"gamma\": 3, \"delta\": 4}[lookup(key_argument, default_value)]",
            "handlers[\n    key_argument\n]",
            "{\"alpha\": 1, \"beta\": 2, \"gamma\": 3}.get(key_argument, default_value)",
            "{\"alpha_value_name_xxxxxxx\": 1, \"delta_value_name_xxxxxxxx\": 2,\n \"epsilon_value_name\": 3}",
            "transform_values({\"alpha\": 1, \"beta\": 22})",
            "transform_values( {\"alpha\": 1, \"beta\": 22} )",
            "transform({\"alpha\": 1, \"beta\": 2222})",
            "transform({\"alpha\": list(), \"beta\": 2})",
            "compute_something(alpha_argument, delta_argument, epsilon_argument, gamma_argument_x)",
            "loop.call_later(timeout_argument, self._handle_timeout_argument, other_argument_xxxx)",
            "compute(\n    a,\n    b,\n)",
            "factory(\n    alpha,\n    beta,\n)()",
            "handlers[lookup(alpha_argument, beta_argument, gamma_argument, delta_argument_xxxxx)]()",
            "(lambda: compute(alpha_argument, beta_argument, gamma_argument, delta_argumentxxxx))()",
            "{\n    \"a\": 1,\n    \"b\": 2,\n}",
            "[\n    first,\n    second,\n]",
            "compute(alpha).transform_everything_now(\n    beta,\n    gamma,\n)",
            "compute(alpha, beta)",
            "dict(alpha_value=1, beta_value=2).get(argument_x, default_value)",
            "transform(list([alpha_value, beta_value]), set(item for item in some_items_name))",
            "dict(alpha_value=list(item for item in some_items_name), beta_value=set([first, second]))",
            "dict(alpha=dict(beta=dict(gamma=1, delta=2), epsilon=3), zeta=4)",
            "compute_values(dict(alpha=1, beta=2), dict(gamma=3, delta=4), list(item for item in items))"
        )]
        value: &str,
        #[values(false, true)] returns: bool,
        #[values(false, true)] reflows_calls: bool,
    ) {
        let (head, closer) = if returns {
            ("    return (", "    )")
        } else {
            ("value = (", ")")
        };
        for (width, text) in settled_at_every_width(value, returns, reflows_calls) {
            let mut rows = text.lines().skip_while(|row| *row != head).skip(1);
            let held = rows
                .next()
                .filter(|_| rows.next().is_some_and(|row| row != closer));
            assert!(
                held.is_none_or(|first| head.len() - 1 + first.trim_start().len() > width),
                "width {width} holds the pair around rows whose opened row fits:\n{text}",
            );
        }
    }

    #[rstest]
    fn a_forecast_value_left_paired_settles_in_one_run(
        #[values(
            "dict(\n    alpha=1,  # first entry\n    delta=2,\n)",
            "tuple([alpha_value, beta_value, gamma_value])",
            "tuple([alpha_value, beta_value, gamma_value, delta_value, epsilon_value, zeta_value])",
            "compute(dict(alpha=1, beta=2)).result_value",
            "handlers[dict(alpha=1, beta=2)[\"alpha\"]]",
            "[compute(\n    a,\n    b,\n)]",
            "list(item for item in some_items_name)[index_value]",
            "dict(alpha_value=1, beta_value=2) | dict(gamma_value=3, delta_value=4)"
        )]
        value: &str,
        #[values(false, true)] returns: bool,
        #[values(false, true)] reflows_calls: bool,
    ) {
        settled_at_every_width(value, returns, reflows_calls);
    }

    #[rstest]
    #[case::fractured_call(
        "third = (\n    compute(a,\n        b)\n)\n",
        "third = compute(a, b)\n"
    )]
    #[case::fractured_dict(
        "value = (\n    {\"alpha\": 1,\n     \"delta\": 2}\n)\n",
        "value = {\"alpha\": 1, \"delta\": 2}\n"
    )]
    #[case::fractured_set_comprehension(
        "value = (\n    {item\n     for item in range(10)}\n)\n",
        "value = set(range(10))\n"
    )]
    #[case::fractured_list_comprehension(
        "value = (\n    [item.name\n     for item in items]\n)\n",
        "value = [item.name for item in items]\n"
    )]
    #[case::fractured_subscript(
        "value = (\n    table[alpha,\n          beta]\n)\n",
        "value = table[alpha, beta]\n"
    )]
    #[case::fractured_set_comprehension_whose_rewrite_lands_at_the_budget(
        &format!("value_{0} = (\n    {{item\n     for item in range(10)}}\n)\n", "k".repeat(65)),
        &format!("value_{0} = set(range(10))\n", "k".repeat(65))
    )]
    #[case::fractured_dict_rejoining_at_the_budget_under_a_long_target(
        &format!("value_{0} = (\n    {{\"alpha\": 1,\n     \"delta\": 2}}\n)\n", "k".repeat(55)),
        &format!("value_{0} = {{\"alpha\": 1, \"delta\": 2}}\n", "k".repeat(55))
    )]
    #[case::fractured_call_reflow_calls_condenses_to_the_budget(
        &format!("value_{0} = (\n    compute(alpha,\n        beta)\n)\n", "k".repeat(59)),
        &format!("value_{0} = compute(alpha, beta)\n", "k".repeat(59))
    )]
    #[case::fractured_dict_call_of_pairs_whose_rewrite_lands_on_one_row(
        "value = (\n    dict([(alpha,\n           beta)])\n)\n",
        "value = {alpha: beta}\n"
    )]
    #[case::call_on_a_one_entry_list_written_across_rows(
        "value = (\n    [\n        alpha\n    ].count(key)\n)\n",
        "value = [alpha].count(key)\n"
    )]
    #[case::call_on_a_fractured_dict(
        "value = (\n    {\"alpha\": 1,\n     \"delta\": 2}.get(key)\n)\n",
        "value = {\"alpha\": 1, \"delta\": 2}.get(key)\n"
    )]
    #[case::fractured_call_rejoining_inside(
        "value = (\n    compute(a,\n        b)\n)\n",
        "value = compute(a, b)\n"
    )]
    #[case::fractured_call_holding_a_call_ahead_of_its_break(
        "value = (\n    compute(inner(a),\n        b)\n)\n",
        "value = compute(inner(a), b)\n"
    )]
    #[case::call_on_a_subscript_slice_written_across_rows(
        "value = (\n    table[alpha,\n          beta].get(key)\n)\n",
        "value = table[alpha, beta].get(key)\n"
    )]
    #[case::call_on_a_list_comprehension_written_across_rows(
        "value = ([item.name\n for item in items].count(key))\n",
        "value = [item.name for item in items].count(key)\n"
    )]
    #[case::call_holding_a_dict_comprehension_written_across_rows(
        "value = (\n    compute({item.name: item\n             for item in items}, key)\n)\n",
        "value = compute({item.name: item for item in items}, key)\n"
    )]
    #[case::call_holding_a_generator_written_across_rows(
        "value = (\n    compute(item.name\n            for item in items)\n)\n",
        "value = compute(item.name for item in items)\n"
    )]
    #[case::call_on_a_subscript_of_a_call_with_empty_brackets_across_rows(
        "value = (\n    obj.compute(\n    )[alpha].get(key)\n)\n",
        "value = obj.compute()[alpha].get(key)\n"
    )]
    #[case::call_on_a_comprehension_over_a_call_with_empty_brackets_across_rows(
        "value = (\n    [x.name for x in fetch(\n    )].count(key)\n)\n",
        "value = [x.name for x in fetch()].count(key)\n"
    )]
    #[case::call_on_a_simplified_comprehension_over_a_call_with_empty_brackets_across_rows(
        "value = (\n    [x for x in fetch(\n    )].count(key)\n)\n",
        "value = list(fetch()).count(key)\n"
    )]
    #[case::call_on_a_fractured_subscript_of_a_call_with_empty_brackets_across_rows(
        "value = (\n    dict(\n    )[alpha,\n       beta].get(key)\n)\n",
        "value = {}[alpha, beta].get(key)\n"
    )]
    #[case::comprehension_over_a_call_with_empty_brackets_across_rows(
        "value = (\n    [x.name for x in fetch(\n    )]\n)\n",
        "value = [x.name for x in fetch()]\n"
    )]
    #[case::subscript_of_a_call_with_empty_brackets_across_rows(
        "value = (\n    obj.compute(\n    )[alpha]\n)\n",
        "value = obj.compute()[alpha]\n"
    )]
    #[case::call_holding_a_one_entry_list_whose_closer_row_holds_more_arguments(
        "value = (\n    compute([\n        alpha\n    ], key)\n)\n",
        "value = compute([alpha], key)\n"
    )]
    #[case::call_without_arguments_on_a_subscript_of_a_one_entry_list(
        "value = (\n    table[[\n        alpha\n    ], beta].items()\n)\n",
        "value = table[[alpha], beta].items()\n"
    )]
    #[case::count_exploded_call_on_a_comprehension_over_a_call_with_empty_brackets_across_rows(
        "value = (\n    [x.name for x in fetch(\n    )].run(a=1, b=2, c=3, d=4)\n)\n",
        "value = [x.name for x in fetch()].run(\n    a = 1,\n    b = 2,\n    c = 3,\n    d = 4\n)\n"
    )]
    #[case::fractured_count_exploded_call_on_a_comprehension_over_a_call_with_empty_brackets(
        "value = (\n    [x.name for x in fetch(\n    )].run(a=1, b=2,\n        c=3, d=4)\n)\n",
        "value = [x.name for x in fetch()].run(\n    a = 1,\n    b = 2,\n    c = 3,\n    d = 4\n)\n"
    )]
    #[case::call_on_a_comprehension_shedding_nested_pairs_to_the_budget(
        &format!("value_{0} = (\n    [(x.name) for x in (fetch(\n    ))].count(key)\n)\n", "k".repeat(43)),
        &format!("value_{0} = [x.name for x in fetch()].count(key)\n", "k".repeat(43))
    )]
    #[case::fractured_comprehension_shedding_nested_pairs_to_the_budget(
        &format!("value_{0} = (\n    [(x.name)\n     for x in (items)]\n)\n", "k".repeat(56)),
        &format!("value_{0} = [x.name for x in items]\n", "k".repeat(56))
    )]
    #[case::dict_call_with_empty_brackets_across_rows(
        "value = (\n    dict(\n    )\n)\n",
        "value = {}\n"
    )]
    #[case::empty_dict_across_rows("value = (\n    {\n    }\n)\n", "value = {}\n")]
    #[case::attribute_after_a_call(
        "value = (\n    compute(alpha,\n        beta).result\n)\n",
        "value = compute(alpha, beta).result\n"
    )]
    #[case::await_of_a_call(
        "async def f():\n    value = (\n        await compute(alpha,\n            beta)\n    )\n    return value\n",
        "async def f():\n    value = await compute(alpha, beta)\n    return value\n"
    )]
    #[case::lambda_whose_body_is_a_call(
        "value = (\n    lambda: compute(alpha,\n        beta)\n)\n",
        "value = lambda: compute(alpha, beta)\n"
    )]
    #[case::conditional_holding_a_call(
        "value = (\n    compute(alpha,\n        beta) if ready else None\n)\n",
        "value = compute(alpha, beta) if ready else None\n"
    )]
    #[case::call_whose_row_reaches_the_budget_with_its_semicolon(
        &format!("value_{0} = (\n    compute(alpha,\n        beta)\n);\n", "k".repeat(58)),
        &format!("value_{0} = compute(alpha, beta);\n", "k".repeat(58))
    )]
    #[case::call_whose_row_passes_the_budget_by_its_semicolon(
        &format!("value_{0} = (\n    compute(alpha,\n        beta)\n);\n", "k".repeat(59)),
        &format!("value_{0} = compute(\n    alpha,\n    beta\n);\n", "k".repeat(59))
    )]
    #[case::call_whose_row_reaches_the_budget_with_the_statement_after_it(
        &format!("value_{0} = (\n    compute(alpha,\n        beta)\n); other = 1\n", "k".repeat(48)),
        &format!("value_{0} = compute(alpha, beta); other = 1\n", "k".repeat(48))
    )]
    #[case::call_whose_row_passes_the_budget_by_the_statement_after_it(
        &format!("value_{0} = (\n    compute(alpha,\n        beta)\n); other = 1\n", "k".repeat(49)),
        &format!("value_{0} = compute(\n    alpha,\n    beta\n); other = 1\n", "k".repeat(49))
    )]
    fn a_pair_around_an_interior_a_later_rule_joins_settles_in_one_run(
        #[case] src: &str,
        #[case] expected: &str,
    ) {
        let pipeline = Pipeline::with_defaults(&Config::default());
        let once = pipeline.format(parse(src)).expect("the first run formats");
        assert_eq!(once.text(), expected);
        let twice = pipeline
            .format_once(parse(expected))
            .expect("the second run formats");
        assert_eq!(twice.text(), expected);
    }

    #[rstest]
    fn a_value_a_later_rule_joins_settles_in_one_run_at_every_width(
        #[values(
            "[[\n    alpha_value_name\n], beta_value_name_long]",
            "[x for x in fetch(\n)].count(key)",
            "dict(\n)[alpha,\n beta].get(key)",
            "compute([item.name for item in fetch(\n)], key_argument)",
            "table[lookup([\n    alpha\n], beta)].get(key)",
            "[item.name for item in fetch(\n) if item.compute(\n)].count(key)",
            "[item.name for item in fetch(\n) if item.compute(\n)].count(key_argument_name)",
            "compute([item.name for item in fetch(\n) if item.enabled], key_argument)",
            "[x.name for x in fetch(\n    alpha, beta\n)].count(key_argument_name)",
            "[x.name for x in fetch(\n)].run(a=1, b=2, c=3, d=4)",
            "table[lookup([\n    alpha\n], beta)].items()",
            "{\"alpha\": [\n    alpha\n], \"beta\": 2, \"gamma\": 3, \"delta\": 4}",
            "[(x.name) for x in (fetch(\n))].count(key)",
            "[(x.name)\n for x in (items)]",
            "{\n    \"alpha\": lookup_the_value(item.name\n    for item in key)}",
            "compute((alpha_value),\n    table[(beta_value)])"
        )]
        value: &str,
        #[values(false, true)] returns: bool,
        #[values(false, true)] reflows_calls: bool,
    ) {
        let src = paired(value, returns);
        for (width, pipeline) in pipelines_at_every_width(reflows_calls) {
            let once = pipeline.format(parse(&src)).expect("the first run formats");
            let twice = pipeline
                .format_once(parse(once.text()))
                .expect("the second run formats");
            assert_eq!(twice.text(), once.text(), "width {width}, from:\n{src}");
        }
    }

    #[test]
    fn a_dict_call_on_a_dict_past_the_entry_cap_opens_at_every_width_its_pair_fits() {
        let src =
            "value = (\n    dict({\"alpha\": 1, \"beta\": 2, \"gamma\": 3, \"delta\": 4})\n)\n";
        for width in 51..=54 {
            assert_eq!(
                configured(src, |config| config.code_line_length =
                    NonZeroUsize::new(width)),
                "value = dict({\"alpha\": 1, \"beta\": 2, \"gamma\": 3, \"delta\": 4})\n",
                "width {width}",
            );
        }
    }

    #[test]
    fn a_call_on_a_dict_comprehension_call_holds_wherever_its_rewritten_row_runs_past_the_budget() {
        let src = "value = (\n    dict((key, val.attr) for key, val in some_items_name).get(argument_x, default_value)\n)\n";
        for width in 30..=59 {
            assert_eq!(
                configured(src, |config| config.code_line_length =
                    NonZeroUsize::new(width)),
                src,
                "width {width}",
            );
        }
    }

    #[test]
    fn a_value_simplify_comprehensions_rewrites_over_two_trips_is_measured_as_its_first() {
        let written = paired(
            "list(item for item in dict(alpha_value=1, beta_value=2, gamma_value=3))",
            false,
        );
        let landed = paired(
            "list(item for item in {\"alpha_value\": 1, \"beta_value\": 2, \"gamma_value\": 3})",
            false,
        );
        for width in 30..=88 {
            let mut config = Config {
                code_line_length: NonZeroUsize::new(width),
                ..Config::default()
            };
            let pipeline = Pipeline::with_defaults(&config);
            config.rules.reflow_spanning_parentheses.enabled = false;
            let rewritten = Pipeline::with_defaults(&config)
                .format_once(parse(&written))
                .expect("the rewritten value formats");
            config.rules.simplify_comprehensions.enabled = false;
            let literal = Pipeline::with_defaults(&config)
                .format_once(parse(&landed))
                .expect("the landed value formats");
            assert_eq!(rewritten.text(), literal.text(), "width {width}");
            let settled = pipeline
                .format(parse(&written))
                .expect("the settled value formats");
            let again = pipeline
                .format_once(parse(settled.text()))
                .expect("the second trip formats");
            assert_eq!(settled.text(), again.text(), "width {width}");
            assert!(pipeline.unsettled(&settled).is_empty(), "width {width}");
        }
    }

    #[rstest]
    fn a_broken_receiver_beside_an_operand_settles_in_one_run(
        #[values(
            "table[alpha,\n    item.name].first(\n    fetch(alpha).value\n)\nor b",
            "[item.name\n    for item in fetch(alpha)].first(\n    fetch(alpha).value\n)\nor b",
            "b\nor table[alpha,\n    item.name].first(\n    fetch(alpha).value\n)"
        )]
        value: &str,
        #[values(false, true)] returns: bool,
    ) {
        settled_at_every_width(value, returns, true);
    }

    #[rstest]
    #[case::operator("value = (((a or b))) and c\n")]
    #[case::condition("if ((a or b)) and c:\n    pass\n")]
    #[case::negated("flag = not ((a or b))\n")]
    #[case::receiver("value = (((alpha or beta))).gamma\n")]
    #[case::argument("value = compute(\n    ((alpha or beta)) and gamma,\n    delta,\n)\n")]
    fn kept_layers_outside_a_fold_stay_as_written(
        #[case] src: &str,
        #[values(48, 88)] width: usize,
    ) {
        let actual = configured(src, |config| {
            config.code_line_length = NonZeroUsize::new(width)
        });
        assert_eq!(actual, src);
    }

    #[rstest]
    #[case::kept(
        "ready = (\n    ((server.up or server.warm))\n    and cache.warm\n)\n",
        "ready = (server.up or server.warm) and cache.warm\n"
    )]
    #[case::shed(
        "result = (\n    fetch((((alpha))))\n    and ready\n)\n",
        "result = fetch(alpha) and ready\n"
    )]
    #[case::beside_a_kept_pair(
        "a = (((b or c))) and d; r = (\n    f((((x))))\n    and y\n)\n",
        "a = (((b or c))) and d; r = f(x) and y\n"
    )]
    fn only_a_fold_loses_the_extra_layers_in_one_trip(#[case] src: &str, #[case] expected: &str) {
        assert_eq!(applied(src, true), expected);
        assert_eq!(applied(expected, true), expected);
    }

    #[rstest]
    #[case::receiver("value = (\n  (a or a)\n)[k]\n", "value = (a or a)[k]\n")]
    #[case::beside_an_operator("value = (\n  (a or a)\n)[k] + c\n", "value = (a or a)[k] + c\n")]
    #[case::tripled("value = (\n  ((a or a))\n)[k]\n", "value = (a or a)[k]\n")]
    #[case::one_row("value = ((a or a))[k]\n", "value = ((a or a))[k]\n")]
    #[case::unjoined_attribute(
        "value = (\n    (alpha or beta)\n).gamma\n",
        "value = (\n    alpha or beta\n).gamma\n"
    )]
    #[case::past_the_budget(
        "value = (\n    (alpha_value or beta_value)\n)[key_name]\n",
        "value = (\n    alpha_value or beta_value\n)[key_name]\n"
    )]
    fn a_kept_pair_across_rows_loses_its_extra_layers_in_one_trip(
        #[case] src: &str,
        #[case] expected: &str,
    ) {
        let pipeline = Pipeline::with_defaults(&Config {
            code_line_length: NonZeroUsize::new(30),
            ..Config::default()
        });
        let once = pipeline
            .format_once(parse(src))
            .expect("the first trip formats");
        assert_eq!(once.text(), expected);
        let twice = pipeline
            .format_once(parse(expected))
            .expect("the second trip formats");
        assert_eq!(twice.text(), expected);
    }

    #[test]
    fn an_operand_opening_on_a_bracket_rehangs_its_rows_beside_an_operator() {
        let src = "value = (\n    lookup_table[\n          first_key_name\n    ]\n    and fallback_value_name\n)\n";
        assert_eq!(
            configured(src, |config| config.code_line_length =
                NonZeroUsize::new(30)),
            "value = (\n    lookup_table[\n        first_key_name\n    ]\n    and fallback_value_name\n)\n",
        );
    }

    #[test]
    fn a_module_of_paired_dict_calls_measures_every_rewrite_against_one_reparse() {
        let src: String = (0..PAIRED_DICT_CALLS)
            .map(|index| {
                format!(
                    "value_{index} = (\n    dict(alpha_value={index}, beta_value=2, gamma_value=3)\n)\n"
                )
            })
            .collect();
        let config = Config {
            code_line_length: NonZeroUsize::new(50),
            ..Config::default()
        };
        let source = parse(&src);
        let rule = ReflowParentheses::from_config(&config);
        let started = Instant::now();
        let groups = rule.apply(&source);
        let elapsed = started.elapsed();
        assert_eq!(groups.len(), PAIRED_DICT_CALLS);
        assert!(elapsed < PAIRED_DICT_CALLS_BOUND, "{elapsed:?}");
    }

    #[test]
    fn widening_dict_comprehension_in_condition_settles_in_one_pass() {
        let src = "if (cond_1 and cond_2 and dict(a=1, b=2, c=3, d=4, e=5, f=6, g=7, h=8, i=9, j=10)):\n    pass\n";
        let pipeline = Pipeline::with_filters(
            &Config::default(),
            &[ReflowParentheses::SLUG, SimplifyComprehensions::SLUG],
            &[],
        )
        .trips(1);
        let once = pipeline
            .format_once(parse(src))
            .expect("the first trip formats");
        let twice = pipeline
            .format_once(parse(once.text()))
            .expect("the second trip formats");
        assert_eq!(once.text(), twice.text());
    }
}
