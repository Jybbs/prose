//! Runs the enabled rules against a source file in deterministic order.
//!
//! Each rule returns its fix groups as a `Vec<Vec<Edit>>` and its lint
//! findings as a `Vec<Diagnostic>`. The pipeline splices the edits of a
//! batch of consecutive rules into a fresh buffer in one pass, then
//! reparses before handing the new `Source` to the next batch, carrying
//! into it the tables every member declares its edits leave standing. A
//! module's output is checked for a compile error once, after its last
//! batch, and a notebook's after every batch. Registration order follows
//! the data dependency, seating every rule that mutates a line's width,
//! a group's member order, or a statement's position ahead of every
//! rule that reads one, and a rule joins a batch only beside rules the
//! registry declares it independent of. A run takes the rules in trips,
//! each reading the text the trip ahead of it left, until one leaves the
//! text as it read it, one settles it, or the eight a run allows have
//! each edited. A trip opening at the first rule settles it by reading
//! again, before it ends, each rule an edit reaches through the
//! registry's reopening and dependency declarations, and ends the run
//! once no marks remain or a pass leaves the text it read unchanged. The
//! settle check re-applies the enabled rules to a
//! completed run's output and names every rule still editing it, a
//! `format` run making it only where its last trip edited and re-applying
//! only the rules that edited on some trip.

use std::{collections::BTreeSet, ops::Range, path::Path, slice};

use itertools::Itertools;
use ruff_diagnostics::Edit;
use ruff_python_ast::{PySourceType, PythonVersion};
use ruff_python_parser::ParseError;

use crate::{
    diagnostics::{Diagnostic, fired_rules},
    rules::{Rule, RuleId, reruns_of, shares_of},
    source::{BUFFER_NAME, Refusal, Source, SourceError, Target},
};

mod batch;
mod error;
mod filter;
mod held;
#[cfg(feature = "native")]
mod native;

use batch::{Batch, Spliceable, rebuilt};
pub use error::PipelineError;
pub(crate) use filter::prepared_groups;
use filter::{reported_groups, settled_lints};
pub(crate) use held::Held;

/// The fix groups each seat's rule held against one buffer, indexed by
/// seat, `None` for a rule no pass read against it.
type SeatGroups = Vec<Option<Vec<Vec<Edit>>>>;

/// How many trips through the enabled rules a run takes before it stops
/// with a rule still editing. The deepest of 567,444 generated layouts
/// settles in three.
const TRIPS: usize = 8;

/// Ordered sequence of enabled rules, run against each source file.
pub struct Pipeline {
    /// The seats a worklist trip reads again after each seat's rule
    /// lands edits, `None` where a rule outside the registry leaves no
    /// column to read them from.
    reruns: Option<Vec<Vec<usize>>>,
    rules: Vec<Box<dyn Rule>>,
    /// The earlier seats each seat's rule shares a splice with under
    /// [`Sharing::Declared`].
    shares: Vec<Vec<usize>>,
    sharing: Sharing,
    target: Target,
    trips: usize,
}

impl Pipeline {
    /// The rerun passes the first trip of a run at the shipped trip
    /// limit allows.
    pub const RERUNS: usize = rerun_passes(TRIPS);

    /// Constructs a pipeline that performs no rewrites.
    pub fn empty() -> Self {
        Self::from_rules(Vec::new())
    }

    pub(crate) fn from_rules(rules: Vec<Box<dyn Rule>>) -> Self {
        let ids = rules.iter().map(|rule| rule.id()).collect_vec();
        let (shares, reruns) = (shares_of(&ids), reruns_of(&ids));
        Self {
            reruns,
            rules,
            shares,
            sharing: Sharing::default(),
            target: Target::Unset,
            trips: TRIPS,
        }
    }

    /// Sets which rules a run lets share a splice and a parse.
    #[must_use]
    pub fn sharing(mut self, sharing: Sharing) -> Self {
        self.sharing = sharing;
        self
    }

    /// Sets the target the syntax check and the compile gate hold a
    /// source to, every version the parser models where `target_version`
    /// is `None`.
    #[must_use]
    pub(crate) fn targeting(mut self, target_version: Option<PythonVersion>) -> Self {
        self.target = Target::from(target_version);
        self
    }

    /// Sets how many trips through the rules a run takes at most, one
    /// leaving a rule's own second edit standing for the settle check to
    /// name.
    #[must_use]
    pub fn trips(mut self, most: usize) -> Self {
        self.trips = most;
        self
    }

    /// The diagnostics [`diagnose`](Self::diagnose) collects, paired
    /// with the seat of the first rule holding a fix group against
    /// `source`, or `None` where no rule holds one, and, where `retain`
    /// is set, the fix groups each seat's rule held, `None` for a seat
    /// the pass left unread. A fold over this same buffer reaches its
    /// first edit at that seat, and a `None` leaves that fold nothing to
    /// apply.
    fn diagnosed(
        &self,
        source: &Source,
        retain: bool,
    ) -> (Vec<Diagnostic>, Option<usize>, SeatGroups) {
        let mut diagnostics = Vec::new();
        let mut edits_at = None;
        let mut held = vec![None; if retain { self.rules.len() } else { 0 }];
        if source.suppression_map().file_is_suppressed() {
            return (diagnostics, edits_at, held);
        }
        let read = read_each(&self.rules, |rule| {
            rule.reports_as_written()
                .then(|| prepared_groups(&**rule, source))
        });
        for (seat, (rule, read)) in self.rules.iter().zip(read).enumerate() {
            let reports = read.is_some();
            let groups = match read {
                Some(groups) => groups,
                None if edits_at.is_some() => continue,
                None => prepared_groups(&**rule, source),
            };
            if !groups.is_empty() {
                edits_at.get_or_insert(seat);
            }
            if retain {
                held[seat] = Some(groups.clone());
            }
            if reports {
                let written = reported_groups(&**rule, source).unwrap_or(groups);
                diagnostics.extend(format_diagnostics(&**rule, written));
            }
        }
        diagnostics.extend(settled_lints(&self.rules, source));
        (diagnostics, edits_at, held)
    }

    /// Folds the rules seated in `seats` over `source` in batches, each
    /// checked against `gate` where it is set.
    ///
    /// `held` carries the fix groups a diagnose pass computed against
    /// `source`. Until a close splices a member, each rule takes its
    /// groups from there instead of reading the buffer again, and every
    /// rule behind such a close reads the buffer.
    ///
    /// With reruns left, each rule that lands edits marks the seats its
    /// [`reruns`](Self::reruns) entry names. Each further pass reads only
    /// those seats, in order, until no mark stands or `rerun_limit` of
    /// those passes have run. A pass that leaves its own input unchanged
    /// ends the run and returns where its diagnostics open. Restoring the
    /// input of an earlier pass still counts as a change.
    ///
    /// # Errors
    ///
    /// Returns the `PipelineError`
    /// [`reparse_or_reject`](error::reparse_or_reject) reports for a
    /// rule's output.
    fn fold_batches(
        &self,
        mut source: Source,
        mut diagnostics: Option<&mut Vec<Diagnostic>>,
        seats: Range<usize>,
        gate: Option<Target>,
        held: Option<&SeatGroups>,
        rerun_limit: usize,
    ) -> Result<(Source, Option<usize>), PipelineError> {
        let replays = self.sharing == Sharing::Declared;
        let mut batch = Batch::default();
        let mut opening = held;
        let marks = self.reruns.as_ref().filter(|_| rerun_limit > 0);
        let mut dirty = vec![false; marks.map_or(0, Vec::len)];
        let mut reruns = 0;
        let mut next = seats.start;
        loop {
            let mut entry = None;
            let pass_at = diagnostics.as_deref().map_or(0, Vec::len);
            for seat in next..seats.end {
                if reruns > 0 && !dirty[seat] {
                    continue;
                }
                if marks.is_some() {
                    dirty[seat] = false;
                }
                let rule = &self.rules[seat];
                let joins = match self.sharing {
                    Sharing::Always => true,
                    Sharing::Declared => batch.shares_with(&self.shares[seat]),
                    Sharing::Never => false,
                };
                if !joins {
                    if !batch.is_empty() {
                        opening = None;
                    }
                    source = batch.close(source, gate, replays)?;
                }
                let landing = match opening.and_then(|groups| groups[seat].clone()) {
                    Some(groups) => {
                        Spliceable::from_groups(&**rule, groups).filter(Spliceable::lands)
                    }
                    None => Spliceable::landing(&**rule, &source),
                };
                let Some(mut spliceable) = landing else {
                    continue;
                };
                if batch.conflicts_with(&spliceable.edits) {
                    opening = None;
                    source = batch.close(source, gate, replays)?;
                    let Some(reread) = Spliceable::landing(&**rule, &source) else {
                        continue;
                    };
                    spliceable = reread;
                }
                debug_assert!(
                    spliceable.rewrites(&source),
                    "rule `{}` emitted edits that produced identical text",
                    rule.id(),
                );
                if let Some(collected) = diagnostics.as_deref_mut() {
                    collected.extend(format_diagnostics(&**rule, spliceable.groups));
                }
                entry.get_or_insert_with(|| source.source_file().clone());
                batch.push(seat, &**rule, spliceable.edits);
                if let Some(marks) = marks {
                    for &reader in &marks[seat] {
                        dirty[reader] = true;
                    }
                }
            }
            source = batch.close(source, gate, replays)?;
            if entry.is_none_or(|before| source.text() == before.source_text()) {
                return Ok((source, Some(pass_at)));
            }
            let Some(first) = dirty.iter().position(|&marked| marked) else {
                return Ok((
                    source,
                    marks.map(|_| diagnostics.as_deref().map_or(0, Vec::len)),
                ));
            };
            if reruns >= rerun_limit {
                return Ok((source, None));
            }
            opening = None;
            reruns += 1;
            next = first;
        }
    }

    /// Folds each rule's edits into `source` in registration order
    /// across `seats`, splicing a batch of rules in one pass and
    /// reparsing between batches, and extending `diagnostics` with each
    /// rule's format findings when the caller supplies one. A batch
    /// closes ahead of a rule whose edits overlap one it holds, and
    /// ahead of a rule the run's [`Sharing`] keeps out of it.
    ///
    /// `seats` bounds the fold to the rules seated in that range.
    /// [`run_as_written`](Self::run_as_written) opens at the first seat
    /// a [`diagnosed`](Self::diagnosed) pass found editing, leaving
    /// every rule ahead of it with no fix group for this fold to
    /// re-derive, and [`format_span`](Self::format_span) resumes behind
    /// a prefix another fold produced. The compile gate reads the
    /// segment's entry source, and a module checks the text the last
    /// batch leaves once. Where that text fails to compile, or a batch
    /// fails to parse, the fold runs again from its entry source with the
    /// check after every batch, so the error and the rule it names are
    /// the ones the per-batch check reports. A notebook keeps the check
    /// after every batch. Returns the folded source and the start of
    /// the settling pass's diagnostics, if a pass settled it.
    ///
    /// # Errors
    ///
    /// Returns the `PipelineError`
    /// [`reparse_or_reject`](error::reparse_or_reject) reports for a
    /// rule's output.
    fn fold_rules(
        &self,
        source: Source,
        mut diagnostics: Option<&mut Vec<Diagnostic>>,
        seats: Range<usize>,
        held: Option<&SeatGroups>,
        rerun_limit: usize,
    ) -> Result<(Source, Option<usize>), PipelineError> {
        let gate = self.gate(&source);
        let Some(target) = gate.filter(|_| !source.is_notebook()) else {
            return self.fold_batches(source, diagnostics, seats, gate, held, rerun_limit);
        };
        let entry = source.entry_buffer();
        let kept = diagnostics.as_deref().map_or(0, Vec::len);
        if let Ok((folded, settled)) = self.fold_batches(
            source,
            diagnostics.as_deref_mut(),
            seats.clone(),
            None,
            held,
            rerun_limit,
        ) && folded.semantic_error(target).is_none()
        {
            return Ok((folded, settled));
        }
        if let Some(collected) = diagnostics.as_deref_mut() {
            collected.truncate(kept);
        }
        self.fold_batches(
            rebuilt(entry),
            diagnostics,
            seats,
            Some(target),
            held,
            rerun_limit,
        )
    }

    /// Folds the rules over `source` in trips, the first opening at seat
    /// `first` and each later one at the top, until a trip leaves the text
    /// as it read it or settles it. Returns the source, true where every
    /// trip this pipeline allows edited, and where the final pass's
    /// diagnostics open in `diagnostics`.
    ///
    /// # Errors
    ///
    /// Returns the `PipelineError` [`fold_rules`](Self::fold_rules)
    /// reports for a rule's output on any trip.
    fn fold_trips(
        &self,
        mut source: Source,
        mut diagnostics: Option<&mut Vec<Diagnostic>>,
        first: usize,
        held: Option<&SeatGroups>,
    ) -> Result<(Source, bool, usize), PipelineError> {
        let (mut opened, mut held) = (first, held);
        let mut last_trip_at = 0;
        let mut remaining = self.trips;
        while remaining > 0 {
            last_trip_at = diagnostics.as_deref().map_or(0, Vec::len);
            let rerun_limit = if opened == 0 && self.reruns.is_some() {
                rerun_passes(remaining)
            } else {
                0
            };
            let settled;
            (source, settled) = self.fold_rules(
                source,
                diagnostics.as_deref_mut(),
                opened..self.rules.len(),
                held.take(),
                rerun_limit,
            )?;
            if let Some(pass_at) = settled {
                return Ok((source, false, pass_at));
            }
            remaining -= 1 + rerun_limit;
            opened = 0;
        }
        Ok((source, true, last_trip_at))
    }

    /// Returns the target each rule's output is checked against, or
    /// `None` when `source` does not itself compile, which disarms the
    /// gate for the run.
    fn gate(&self, source: &Source) -> Option<Target> {
        source
            .semantic_error(self.target)
            .is_none()
            .then_some(self.target)
    }

    /// The walk [`settle_report`](Self::settle_report),
    /// [`unsettled`](Self::unsettled), and
    /// [`unsettled_among`](Self::unsettled_among) share, narrowed to the
    /// rules `keep` admits, tracing each rule's probe under `pass` and
    /// weaving the first editing rule's text as the witness only where
    /// `witness` is set.
    fn settle_walk(
        &self,
        source: &Source,
        pass: &'static str,
        keep: impl Fn(RuleId) -> bool,
        witness: bool,
    ) -> SettleReport {
        let mut report = SettleReport::default();
        if source.suppression_map().file_is_suppressed() {
            return report;
        }
        let kept: Vec<&dyn Rule> = self
            .rules
            .iter()
            .map(|rule| &**rule)
            .filter(|rule| keep(rule.id()))
            .collect();
        for rule in &kept {
            crate::source::trace::reapplied(pass, rule.id());
        }
        let probed = read_each(&kept, |rule| Spliceable::of(*rule, source));
        for (rule, spliceable) in kept.iter().zip(probed) {
            let rule_id = rule.id();
            let Some(spliceable) = spliceable else {
                continue;
            };
            if !spliceable.lands() || !spliceable.rewrites(source) {
                report.unlanded.push(rule_id);
                continue;
            }
            report.editing.push(rule_id);
            if witness && report.witness.is_none() {
                report.witness = Some((rule_id, spliceable.woven(source)));
            }
        }
        report
    }

    #[cfg(test)]
    fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.rules.len()
    }

    /// Collects every rule's diagnostics against `source` without
    /// applying edits or reparsing between rules, so each range stays
    /// valid against the original buffer. Format rules contribute one
    /// diagnostic per surviving fix group and lint rules their lint
    /// diagnostics, both filtered through the suppression map exactly as
    /// [`run`](Self::run) filters them.
    pub fn diagnose(&self, source: &Source) -> Vec<Diagnostic> {
        self.diagnosed(source, false).0
    }

    /// A rendering of every rule's settings, equal for two pipelines
    /// whose rules were constructed against selections they read
    /// alike.
    pub fn fingerprint(&self) -> String {
        format!("{:?}", self.rules)
    }

    /// One fingerprint per carried rule, in registration order, each
    /// equal to what the rule's own single-rule pipeline renders.
    pub fn fingerprints(&self) -> Vec<String> {
        self.rules
            .iter()
            .map(|rule| format!("{:?}", slice::from_ref(rule)))
            .collect()
    }

    /// Rewrites `source` through every enabled rule until none edits or
    /// the trips run out, skipping the diagnostics [`run`](Self::run)
    /// collects and the lint pass it closes on.
    ///
    /// # Errors
    ///
    /// Returns the `PipelineError` the reparse between rules reports
    /// for a rule's output.
    pub fn format(&self, source: Source) -> Result<Source, PipelineError> {
        if source.suppression_map().file_is_suppressed() {
            return Ok(source);
        }
        self.fold_trips(source, None, 0, None)
            .map(|(formatted, ..)| formatted)
    }

    /// Rewrites `source` through the rules seated in `seats` once,
    /// resuming behind a prefix whose output the caller already holds.
    /// The compile gate reads the segment's entry source.
    ///
    /// # Errors
    ///
    /// Returns the `PipelineError` the reparse between rules reports
    /// for a rule's output.
    ///
    /// # Panics
    ///
    /// Panics when `seats` reaches past the rule count.
    pub fn format_span(
        &self,
        source: Source,
        seats: Range<usize>,
    ) -> Result<Source, PipelineError> {
        self.fold_rules(source, None, seats, None, 0)
            .map(|(folded, _)| folded)
    }

    /// Returns every registered rule's id in a stable order.
    /// Surfaces the same registry that
    /// [`RuleId::from_str`](crate::rules::RuleId) consults.
    pub fn known_ids() -> &'static [RuleId] {
        crate::rules::KNOWN_IDS
    }

    /// Reads `text` in `source_type`'s mode as a buffer named `<source>`
    /// at this pipeline's target, the way the sandbox reads a buffer.
    ///
    /// # Errors
    ///
    /// Returns the `ParseError` [`Source::read`] reports.
    pub fn read(&self, text: &str, source_type: PySourceType) -> Result<Source, ParseError> {
        self.read_named(text, BUFFER_NAME, source_type)
    }

    /// Reads `text` in `source_type`'s mode under `name` at this
    /// pipeline's target, the way the language server reads an open
    /// document under its path.
    ///
    /// # Errors
    ///
    /// Returns the `ParseError` [`Source::read`] reports.
    pub(crate) fn read_named(
        &self,
        text: &str,
        name: &str,
        source_type: PySourceType,
    ) -> Result<Source, ParseError> {
        Source::read(text.to_owned(), name, source_type, self.target)
    }

    /// Reads the file at `path` at this pipeline's target the way the CLI
    /// reads it, `None` where it holds syntax the target rejects and
    /// formatting leaves standing.
    ///
    /// # Errors
    ///
    /// Returns the `SourceError` [`Source::read_path`] reports.
    pub fn read_path<P: AsRef<Path>>(&self, path: P) -> Result<Option<Source>, SourceError> {
        let source = Source::read_path(path, self.target)?;
        Ok(self.refusal(&source).is_none().then_some(source))
    }

    /// Returns the syntax `source` holds that this pipeline's target
    /// rejects and formatting leaves standing, `None` for a source the
    /// target accepts, one a directive at its head suppresses, and one
    /// whose refused syntax the rules rewrite away. A refusal formatting
    /// leaves standing is reported where the source holds it, the first
    /// whose kind the formatted text still holds where one does.
    pub fn refusal(&self, source: &Source) -> Option<Refusal> {
        let refusals = source.refusals(self.target);
        let first = refusals.first()?;
        if source.suppression_map().file_is_suppressed() {
            return None;
        }
        let standing = match self
            .format(source.clone())
            .map(|formatted| formatted.reread(self.target))
        {
            Ok(Ok(formatted)) => formatted.refusals(self.target),
            Ok(Err(_)) | Err(_) => return Some(first.clone()),
        };
        if standing.is_empty() {
            return None;
        }
        refusals
            .iter()
            .find(|refusal| standing.iter().any(|left| left.same_kind(refusal)))
            .unwrap_or(first)
            .clone()
            .into()
    }

    /// Runs every registered rule against `source` in order until none
    /// edits or the trips run out. Returns the rewritten source, the
    /// diagnostics the rules emitted on every trip, and what those trips
    /// came to.
    ///
    /// Lint diagnostics are collected after the rewrites settle, so
    /// every lint range resolves against the returned source. The fired
    /// set is read from the rewrite trips alone.
    ///
    /// File-level `# prose: off` short-circuits to identity. The
    /// suppression map otherwise drops each fix group holding a
    /// suppressed edit, drops an empty group, and filters lint
    /// diagnostics per-line (`# prose: ignore`). Alignment rules
    /// pre-exclude suppressed rows before grouping, so this
    /// group-level pass is a no-op for them.
    ///
    /// # Errors
    ///
    /// Returns `PipelineError::Reparse` when a rule's edit list produces
    /// text that does not re-parse as Python, `PipelineError::Compile`
    /// when it parses but no longer compiles, and `PipelineError::Cell`
    /// when a notebook cell that parsed on its own before the rule ran no
    /// longer does.
    pub fn run(&self, source: Source) -> Result<(Source, Vec<Diagnostic>, Trips), PipelineError> {
        if source.suppression_map().file_is_suppressed() {
            return Ok((source, Vec::new(), Trips::default()));
        }
        let mut diagnostics = Vec::new();
        let (source, capped, last_trip_at) =
            self.fold_trips(source, Some(&mut diagnostics), 0, None)?;
        let fired = fired_rules(&diagnostics);
        diagnostics.extend(settled_lints(&self.rules, &source));
        Ok((
            source,
            diagnostics,
            Trips {
                capped,
                fired,
                last_trip_at,
            },
        ))
    }

    /// What the settle check reads off one walk over `source`, where the
    /// rules still editing and the rules reporting a fix the weave never
    /// lands come off the same fix groups. Reads whichever subset this
    /// pipeline carries, and a file-level `# prose: off` yields an empty
    /// report.
    pub fn settle_report(&self, source: &Source) -> SettleReport {
        self.settle_walk(source, "full", |_| true, true)
    }

    /// One pipeline per rule this pipeline carries, in order, each
    /// holding its rule as this pipeline constructed it, so a rule that
    /// reads a sibling's flag keeps the value this selection gave it.
    pub fn split(self) -> Vec<(RuleId, Self)> {
        let (sharing, target, trips) = (self.sharing, self.target, self.trips);
        self.rules
            .into_iter()
            .map(|rule| {
                let rule_id = rule.id();
                let alone = Self {
                    target,
                    ..Self::from_rules(vec![rule]).sharing(sharing).trips(trips)
                };
                (rule_id, alone)
            })
            .collect()
    }

    /// Returns the target this pipeline holds a source's syntax and each
    /// rule's output to.
    pub fn target(&self) -> Target {
        self.target
    }

    /// The enabled rules whose edits would still rewrite `source`,
    /// empty once the run has settled. A rule whose surviving groups do
    /// not splice, or splice back to the same text, is left out, and
    /// [`settle_report`](Self::settle_report) names those separately.
    pub fn unsettled(&self, source: &Source) -> Vec<RuleId> {
        self.settle_walk(source, "full", |_| true, false).editing
    }

    /// The rules that edited on one of `trips` whose edits would still
    /// rewrite `source`, the settle check a `format` run makes over its
    /// own output. Empty without a walk where the last trip edited
    /// nothing, since that trip already left `source` as every rule
    /// writes it. A rule silent on every trip is left to the full
    /// [`settle_report`](Self::settle_report) walk that `check
    /// --validate` and the settle sweeps run.
    pub fn unsettled_among(&self, source: &Source, trips: &Trips) -> Vec<RuleId> {
        if !trips.capped {
            return Vec::new();
        }
        self.settle_walk(source, "narrowed", |id| trips.fired.contains(&id), false)
            .editing
    }
}

/// What a settle check reads off one walk over a completed run's
/// output.
#[derive(Debug, Default)]
pub struct SettleReport {
    /// The enabled rules whose edits still rewrite the buffer, in
    /// registration order.
    pub editing: Vec<RuleId>,
    /// The enabled rules holding a fix group that splices back to the
    /// same text or does not apply, in registration order.
    pub unlanded: Vec<RuleId>,
    /// The first editing rule and the text its edits weave, the
    /// rewrite a report shows.
    pub witness: Option<(RuleId, String)>,
}

/// Which rules a run lets share a splice and a parse with the editing
/// rules ahead of them.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Sharing {
    /// Every rule, so a run reparses only where a rule's edits overlap
    /// one already batched, the setting the subset probe runs a pair
    /// under to test whether its edits are independent. A batch the
    /// reparse rejects surfaces as [`PipelineError::Batch`] with no
    /// replay.
    Always,
    /// The rules the registry's shared-splice column declares, every
    /// other rule reading the tree the batch ahead of it left.
    #[default]
    Declared,
    /// No rule, so every editing rule reads the tree the rule ahead of
    /// it left, the fold the subset probe measures a batched pair
    /// against.
    Never,
}

/// What a run's trips through the enabled rules came to.
#[derive(Debug, Default)]
pub struct Trips {
    /// True where the run spent every trip it allows, each rerun pass
    /// counting as one, and its last pass still edited, so a further one
    /// may still edit the source it left.
    pub capped: bool,
    /// The rules that edited on any trip.
    pub fired: BTreeSet<RuleId>,
    /// Where the last pass's diagnostics open in the list
    /// [`Pipeline::run`] returns, 0 from every other path.
    pub last_trip_at: usize,
}

/// The format diagnostics `rule`'s surviving fix groups emit, one per
/// group.
fn format_diagnostics(rule: &dyn Rule, groups: Vec<Vec<Edit>>) -> impl Iterator<Item = Diagnostic> {
    let (rule_id, message) = (rule.id(), rule.message());
    groups
        .into_iter()
        .map(move |group| Diagnostic::format(rule_id, group, message.to_owned()))
}

/// `read` over each of `items`, concurrently on the rayon pool where
/// the `native` feature carries it and the caller is not already
/// executing on a rayon worker, returned in the order of `items`.
#[cfg(feature = "native")]
fn read_each<R: Sync, T: Send>(items: &[R], read: impl Fn(&R) -> T + Sync + Send) -> Vec<T> {
    use rayon::iter::{IntoParallelRefIterator, ParallelIterator};

    if items.len() <= 1 || rayon::current_thread_index().is_some() {
        items.iter().map(read).collect()
    } else {
        items.par_iter().map(read).collect()
    }
}

/// `read` over each of `items` in order.
#[cfg(not(feature = "native"))]
fn read_each<R, T>(items: &[R], read: impl Fn(&R) -> T) -> Vec<T> {
    items.iter().map(read).collect()
}

/// The rerun passes a trip opening at the first rule allows with
/// `trips` left, keeping one full trip to confirm any marks the reruns
/// leave.
const fn rerun_passes(trips: usize) -> usize {
    trips.saturating_sub(2)
}

#[cfg(test)]
mod tests;
