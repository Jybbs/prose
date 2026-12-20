//! The soundness repair a permutation runs against its run's binders,
//! pinning each member the arrangement seats across a binding it
//! evaluates, or below a constant it anchors.

use std::{cell::OnceCell, iter, ops::Range};

use itertools::Either;
use ruff_python_ast::Stmt;
use ruff_text_size::{Ranged, TextSize};
use rustc_hash::{FxHashMap, FxHashSet};

use super::{Evaluation, observed_refs, type_alias_values};
use crate::primitives::{
    binding::{is_explicit_type_alias, module_bound_names, single_name_assignment},
    group_map,
    slots::slot_positions,
};

/// The binders and the evaluated names of one run, read against any
/// arrangement of it and fixed for the run, beside each pair of a member
/// and a constant below it that the member anchors.
pub(crate) struct Strands<'a, 'src> {
    anchors: Vec<(usize, usize)>,
    before: Vec<usize>,
    bound_at: FxHashMap<&'src str, Vec<usize>>,
    pinnable: FxHashMap<usize, TextSize>,
    readers: Vec<(usize, &'a [&'src str])>,
}

impl<'a, 'src> Strands<'a, 'src> {
    /// The binders of the `member_name` members and of every other
    /// statement in `order[range]`, the offset each member pins by, and
    /// the names each statement evaluates under `evaluation`.
    pub(crate) fn of(
        body: &'src [Stmt],
        order: &[usize],
        range: &Range<usize>,
        evaluation: Evaluation<'a, 'src>,
        member_name: impl Fn(&'src Stmt) -> Option<&'src str>,
    ) -> Self {
        let slots = || {
            order[range.clone()]
                .iter()
                .copied()
                .map(|at| (&body[at], at))
        };
        let bound_names = |stmt: &'src Stmt| match member_name(stmt) {
            Some(name) => Either::Left(iter::once(name)),
            None => Either::Right(module_bound_names(stmt).into_iter()),
        };
        Self {
            anchors: Vec::new(),
            before: slot_positions(order),
            bound_at: group_map(
                slots().flat_map(|(stmt, at)| bound_names(stmt).map(move |name| (name, at))),
            ),
            pinnable: slots()
                .filter_map(|(stmt, at)| member_name(stmt).map(|_| (at, stmt.start())))
                .collect(),
            readers: slots()
                .map(|(stmt, at)| (at, evaluation.names(stmt)))
                .collect(),
        }
    }

    /// The start offsets of the members `order` seats across a binding
    /// they evaluate or below a constant they anchor, being the members a
    /// repair pins, each crossed pair contributing whichever of its two
    /// sides is a member. An empty set means the arrangement strands
    /// nothing.
    fn stranded(&self, order: &[usize]) -> FxHashSet<TextSize> {
        let position = slot_positions(order);
        self.readers
            .iter()
            .flat_map(|(reader, names)| {
                names.iter().flat_map(move |name| {
                    self.bound_at
                        .get(name)
                        .into_iter()
                        .flatten()
                        .map(move |&binder| (binder, *reader))
                })
            })
            .chain(self.anchors.iter().copied())
            .filter(|&(above, below)| !side_kept(above, below, &self.before, &position))
            .flat_map(|(above, below)| [self.pinnable.get(&above), self.pinnable.get(&below)])
            .flatten()
            .copied()
            .collect()
    }

    /// Holds each member above every later constant whose value takes an
    /// attribute or a subscript of a name the member reads at evaluation
    /// time, directly or through the value of a `type` alias, the order
    /// `band-constants` anchors such a constant in.
    pub(super) fn anchor_observers(
        mut self,
        body: &'src [Stmt],
        evaluation: Evaluation<'a, 'src>,
    ) -> Self {
        if self.pinnable.is_empty() {
            return self;
        }
        let mut ref_to_members: Option<FxHashMap<&'src str, Vec<usize>>> = None;
        for &(constant, _) in &self.readers {
            let Some((_, Some(value))) = single_name_assignment(&body[constant])
                .filter(|_| !is_explicit_type_alias(&body[constant]))
            else {
                continue;
            };
            let observed = observed_refs(value);
            if observed.is_empty() {
                continue;
            }
            let by_ref = ref_to_members.get_or_insert_with(|| {
                let alias_values = if body.iter().any(Stmt::is_type_alias_stmt) {
                    type_alias_values(body)
                } else {
                    FxHashMap::default()
                };
                let mut map: FxHashMap<&'src str, Vec<usize>> = FxHashMap::default();
                for &member in self.pinnable.keys() {
                    for &name in evaluation.refs_of(&body[member]) {
                        map.entry(name).or_default().push(member);
                        if let Some(through) = alias_values.get(name) {
                            for &alias_ref in through {
                                map.entry(alias_ref).or_default().push(member);
                            }
                        }
                    }
                }
                map
            });
            for name in observed {
                if let Some(members) = by_ref.get(name) {
                    for &member in members {
                        if self.before[member] < self.before[constant] {
                            self.anchors.push((member, constant));
                        }
                    }
                }
            }
        }
        self
    }

    /// Runs `permute` against `order`, building `strands` lazily via
    /// `build` only when the first permutation rewrites `order`, and
    /// repairs the result until it strands nothing by re-running with
    /// every stranded member pinned to its pre-permutation slot.
    pub(crate) fn permute_or_repair_lazy(
        strands: &OnceCell<Self>,
        build: impl FnOnce() -> Self,
        order: &mut [usize],
        range: Range<usize>,
        mut permute: impl FnMut(&mut [usize], &FxHashSet<TextSize>) -> bool,
    ) {
        let empty = FxHashSet::default();
        let snapshot = order[range.clone()].to_vec();
        if !permute(order, &empty) {
            return;
        }
        let strands = strands.get_or_init(build);
        let mut stranded = strands.stranded(order);
        if stranded.is_empty() {
            return;
        }
        let mut pinned = stranded;
        for _ in 0..range.len() {
            order[range.clone()].copy_from_slice(&snapshot);
            if !permute(order, &pinned) {
                return;
            }
            stranded = strands.stranded(order);
            if stranded.is_empty() {
                return;
            }
            pinned.extend(stranded);
        }
        order[range].copy_from_slice(&snapshot);
    }
}

/// True when `binding` stays on the side of `reader` that the
/// pre-permutation order `before` seated it. `before` and `position`
/// invert permutations, so a statement binding the name it reads
/// compares equal on both sides and imposes nothing on itself.
fn side_kept(binding: usize, reader: usize, before: &[usize], position: &[usize]) -> bool {
    before[binding].cmp(&before[reader]) == position[binding].cmp(&position[reader])
}
