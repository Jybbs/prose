//! Subset settle probe: every rule alone and every ordered rule pair
//! rewrites a corpus file to a buffer no second pass touches, and every
//! seating that result rests on is declared in the registry.
//!
//! A rule that settles alone and never un-settles an earlier one leaves
//! every larger subset settled, so the singles and the ordered pairs
//! carry the guarantee between them. A pair is read off its two rules
//! run one at a time in the caller's order, each constructed against
//! the pair's own selection, and every single-rule run over a buffer is
//! made once per file and shared by each subset whose rule carries the
//! same settings. Where the later rule's dependency column names the
//! earlier one, the earlier reruns behind each edit of the later, as a
//! run's first trip reruns it, so a pair one trip settles passes and a
//! rerun no column declares still fails. A pair the registry declares independent also runs
//! as one pipeline splicing both rules into a single buffer, and fails
//! on any file where that run differs from the chained one, whereas a
//! pointed sweep reports which undeclared pairs agree on every file
//! they edit together. The fixture tree runs the sweep at every line
//! length and `target-version` the harness carries, because a subset
//! that settles at one budget can still edit its own output at another.
//! The `trees` module holds every rule declaring `PRESERVES_TREE` to its
//! input's tree over the same runs.

use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet},
    fs,
    hash::Hash,
    num::NonZeroUsize,
    path::{Path, PathBuf},
    rc::Rc,
};

use indexmap::{IndexMap, IndexSet};
use itertools::Itertools;
use prose::{
    config::Config,
    pipeline::{Pipeline, PipelineError, Sharing},
    rules::{RuleId, independent, preserves_tree, render_slugs, reruns_of, runs_behind},
    source::Source,
};
use prose_harness::{
    Absorbing, FIXTURES, Hit, TARGETS, Tally, WIDTHS, corpus, env_list_of, note_verified,
    open_slot, pointed_corpus, report_verified, repro_command, setting, subset, swept, target_name,
    target_names, targets_or, unread, verifying, widths_or,
};
use rstest::{fixture, rstest};
use ruff_python_ast::PythonVersion;
use rustc_hash::{FxBuildHasher, FxHashMap};

use trees::check_trees;

mod trees;

#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

/// The environment variable choosing how a scoped run claims its pairs
/// and its joint run.
const PAIRS_VAR: &str = "PROSE_SETTLE_PAIRS";

/// The environment variable naming the rules a sweep touches, every
/// subset holding none of them left unprobed.
const RULES_VAR: &str = "PROSE_SETTLE_RULES";

/// The environment variable taking one share of the pairs as `k/n`,
/// the `k`th of `n` counted from one.
const SHARD_VAR: &str = "PROSE_SETTLE_SHARD";

/// How often one undeclared pair's spliced run matched its chained one
/// over the files both rules edited.
#[derive(Default)]
struct Agreement {
    agreed: usize,
    diverged: usize,
    /// The file sorting first among those the two differed on, whatever
    /// order the sweep reads them in.
    example: Option<String>,
}

impl Agreement {
    fn absorb(&mut self, other: Self) {
        self.agreed += other.agreed;
        self.diverged += other.diverged;
        self.example = self.example.take().into_iter().chain(other.example).min();
    }

    /// Counts one file's verdict, holding the first divergent file as
    /// the example.
    fn record(&mut self, agrees: bool, path: &Path) {
        if agrees {
            self.agreed += 1;
        } else {
            self.diverged += 1;
            self.example
                .get_or_insert_with(|| path.display().to_string());
        }
    }
}

/// One rule's run over one buffer.
#[derive(Clone)]
enum Applied {
    /// The rule rewrote the buffer to this one.
    Changed(Buffer),
    /// The pipeline rejected the rule's output.
    Rejected(Rc<str>),
    /// The rule left the buffer as it was.
    Same,
}

/// The seat in [`Shared::sources`] of one distinct text a sweep reads at one target.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct Buffer(usize);

/// The budgets a sweep builds, folded in the order it lists them.
#[derive(Default)]
struct Built(Vec<Probes>);

impl Absorbing for Built {
    fn absorb(&mut self, other: Self) {
        self.0.extend(other.0);
    }
}

/// How a scoped run claims the subsets it probes, the pairs and the run
/// of [`Probes::joint`] alike.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Claim {
    /// Every subset whose first rule this run scopes, so a set of runs
    /// partitioning the rules probes each exactly once.
    Owned,
    /// Every subset holding a rule this run scopes, so one run reaches
    /// every subset touching them.
    Touching,
}

impl Claim {
    /// Reports whether a run claims the subset `rules`, `held` accepting
    /// each rule the run scopes.
    fn claims(self, rules: &[RuleId], held: impl Fn(&RuleId) -> bool) -> bool {
        match self {
            Claim::Owned => rules.first().is_some_and(held),
            Claim::Touching => rules.iter().any(held),
        }
    }
}

/// The settle walks one file's sweep makes at every `target-version`,
/// since a walk reads the rule and the text alone, the target holding
/// only what a format writes back.
#[derive(Default)]
struct Common {
    /// Whether the rule at a [`Probes::prints`] seat holds no fix group
    /// over the text at a seat in `texts`.
    quiet: FxHashMap<(usize, usize), bool>,
    /// Every distinct text a run read at any target.
    texts: IndexSet<Box<str>, FxBuildHasher>,
}

/// The corpus defects one sweep found, each keyed by its own wording so
/// the same shape across many files reports once.
#[derive(Default)]
struct Findings {
    /// Each reported rule declaring `PRESERVES_TREE` as `false` over the
    /// fixture tree, beside whether any of its rewrites changed the tree,
    /// so a rule that rewrote no fixture holds `false`.
    changing: BTreeMap<RuleId, bool>,
    /// Declared-independent pairs whose spliced run differs from their
    /// chained one.
    divergent: Tally,
    /// Rewrites whose rule declares `PRESERVES_TREE` and whose output
    /// parses to a different tree, beside the run of every such rule
    /// together wherever it changes the tree or the pipeline rejects it.
    reshaped: Tally,
    /// How each undeclared pair's spliced run compared, gathered only
    /// for the pointed sweep that prints it.
    sharing: BTreeMap<[RuleId; 2], Agreement>,
    /// Files the corpus held that the probe could not read, named once
    /// however many widths reached them.
    skipped: BTreeSet<String>,
    /// Seatings the settling rests on, absent from the dependency column.
    undeclared: Tally,
    /// Subsets leaving a rule still editing their own output.
    unsettled: Tally,
}

impl Findings {
    /// Lists the rules declaring `PRESERVES_TREE` as `false` whose
    /// rewrites changed no tree, including a rule that rewrote no fixture.
    fn kept(&self) -> impl Iterator<Item = &RuleId> {
        self.changing
            .iter()
            .filter(|&(_, &reshaped)| !reshaped)
            .map(|(rule, _)| rule)
    }

    /// Renders the rules `kept` lists one line apiece, empty where there
    /// are none.
    fn render_kept(&self) -> String {
        let kept = self.kept().map(|rule| format!("  `{rule}`")).collect_vec();
        if kept.is_empty() {
            return String::new();
        }
        format!(
            "\nrules declaring `PRESERVES_TREE` as `false` that no rewrite shows changing a tree ({}):\n{}",
            kept.len(),
            kept.iter().format("\n"),
        )
    }

    /// The undeclared pairs by how they agreed, one line apiece, for a
    /// pointed sweep to print.
    fn render_sharing(&self) -> String {
        let (agreeing, diverging): (Vec<_>, Vec<_>) = self
            .sharing
            .iter()
            .partition(|(_, agreement)| agreement.diverged == 0);
        let line = |(pair, agreement): &(&[RuleId; 2], &Agreement)| {
            let [earlier, later] = pair;
            let example = agreement
                .example
                .as_deref()
                .map_or_else(String::new, |file| format!(", e.g. {file}"));
            format!(
                "  `{earlier}` then `{later}`: {} of {} runs agree{example}",
                agreement.agreed,
                agreement.agreed + agreement.diverged,
            )
        };
        format!(
            "\nundeclared pairs whose spliced run matches their chained one ({}):\n{}\n\nundeclared pairs whose spliced run diverges from their chained one ({}):\n{}\n",
            agreeing.len(),
            agreeing.iter().map(line).format("\n"),
            diverging.len(),
            diverging.iter().map(line).format("\n"),
        )
    }

    fn total(&self) -> usize {
        self.divergent.len()
            + self.kept().count()
            + self.reshaped.len()
            + self.undeclared.len()
            + self.unsettled.len()
    }
}

impl Absorbing for Findings {
    fn absorb(&mut self, other: Self) {
        self.divergent.absorb(other.divergent);
        self.reshaped.absorb(other.reshaped);
        for (rule, reshaped) in other.changing {
            *self.changing.entry(rule).or_default() |= reshaped;
        }
        for (pair, agreement) in other.sharing {
            self.sharing.entry(pair).or_default().absorb(agreement);
        }
        self.skipped.extend(other.skipped);
        self.undeclared.absorb(other.undeclared);
        self.unsettled.absorb(other.unsettled);
    }
}

/// Every single-rule run one file's sweep at one budget makes, keyed by
/// the seat of the rule in [`Probes::singles`] and the buffer it ran
/// over, in the order the sweep first made each.
struct Memo<'p> {
    probes: &'p Probes,
    runs: IndexMap<(usize, Buffer), Applied, FxBuildHasher>,
    shared: Shared,
}

impl<'p> Memo<'p> {
    /// Opens a memo over the file `source` holds, beside the buffer
    /// holding it.
    fn new(probes: &'p Probes, source: &Source) -> (Self, Buffer) {
        Self::resume(probes, Shared::default(), source)
    }

    /// Opens a memo over the file `source` holds, reading each run
    /// `shared` holds from an earlier budget at the same target.
    fn resume(probes: &'p Probes, shared: Shared, source: &Source) -> (Self, Buffer) {
        let mut memo = Self {
            probes,
            runs: IndexMap::default(),
            shared,
        };
        let file = memo.intern(source);
        (memo, file)
    }

    /// The buffer the rule at `seat` leaves `text` as, `text` itself
    /// where the rule made no edit.
    fn after(&mut self, seat: usize, text: Buffer) -> Result<Buffer, Rc<str>> {
        match self.apply(seat, text) {
            Applied::Changed(out) => Ok(out),
            Applied::Rejected(error) => Err(error),
            Applied::Same => Ok(text),
        }
    }

    /// Whether `pair`'s fold over `text` writes `forward`, made once
    /// across the budgets sharing the fold's fingerprint.
    fn agrees(&mut self, pair: &Pair, text: Buffer, forward: Buffer) -> bool {
        let key = (pair.fold, text, forward);
        if let Some(&agrees) = self.shared.agreements.get(&key) {
            return agrees;
        }
        let agrees = spliced_matches(&pair.folded, self.source(text), self.text(forward));
        self.shared.agreements.insert(key, agrees);
        agrees
    }

    /// The run of the rule at `seat` over `text`, a rule holding no fix
    /// group over it leaving it as it was without a format.
    fn apply(&mut self, seat: usize, text: Buffer) -> Applied {
        let run = (seat, text);
        if let Some(applied) = self.runs.get(&run) {
            return applied.clone();
        }
        let shared = (self.probes.global[seat], text);
        let applied = match self.shared.runs.get(&shared) {
            Some(applied) => applied.clone(),
            None => {
                let applied = self.run(seat, text);
                self.shared.runs.insert(shared, applied.clone());
                applied
            }
        };
        self.runs.insert(run, applied.clone());
        applied
    }

    /// The buffer the rules at `seats` leave `text` as, run first to
    /// second, the first rejection ending the chain.
    fn chain(&mut self, [first, second]: [usize; 2], text: Buffer) -> Result<Buffer, Rc<str>> {
        let opened = self.after(first, text)?;
        self.after(second, opened)
    }

    /// The rules among `seats` still editing `text`, a rejected run
    /// counting as an edit.
    fn editing(&mut self, seats: &[usize], text: Buffer) -> Vec<RuleId> {
        let probes = self.probes;
        seats
            .iter()
            .filter(|&&seat| !matches!(self.apply(seat, text), Applied::Same))
            .map(|&seat| probes.singles[seat].rule)
            .collect()
    }

    /// The buffer holding `source`'s text, storing a clone of `source`
    /// where the memo holds no buffer with that text.
    fn intern(&mut self, source: &Source) -> Buffer {
        let text = source.text();
        let shared = &mut self.shared;
        Buffer(shared.sources.get_index_of(text).unwrap_or_else(|| {
            let (at, _) = shared.common.texts.insert_full(Box::from(text));
            shared.texts.push(at);
            shared
                .sources
                .insert_full(Box::from(text), source.clone())
                .0
        }))
    }

    /// The run of `joint` over `text`, made once across the budgets
    /// sharing its fingerprint.
    fn joint(&mut self, joint: &Pipeline, text: Buffer) -> Result<Buffer, Rc<str>> {
        let key = (self.probes.joint_seat, text);
        if let Some(ran) = self.shared.joints.get(&key) {
            return ran.clone();
        }
        let ran = match joint.format(self.source(text).clone()) {
            Ok(after) => Ok(self.intern(&after)),
            Err(error) => Err(Rc::from(error.to_string())),
        };
        self.shared.joints.insert(key, ran.clone());
        ran
    }

    /// The buffer one trip leaves `forward` as, the chain of `pair`'s
    /// rules over `text`: where [`Pair::reruns`] holds, the earlier rule
    /// reruns behind each edit of the later and the later behind each
    /// edit of the earlier, over at most the [`Pipeline::RERUNS`] passes
    /// a run's first trip allows, the first rejection ending the trip.
    fn rerun(&mut self, pair: &Pair, text: Buffer, forward: Buffer) -> Result<Buffer, Rc<str>> {
        if !pair.reruns {
            return Ok(forward);
        }
        let [first, second] = pair.seats;
        let (mut read, mut left) = (self.after(first, text)?, forward);
        for _ in 0..Pipeline::RERUNS {
            if left == read {
                break;
            }
            read = self.after(first, left)?;
            if read == left {
                break;
            }
            left = self.after(second, read)?;
        }
        Ok(left)
    }

    /// Whether rewriting `before` to `after` changes the tree, compared
    /// once per pair of buffers.
    fn reshapes(&mut self, before: Buffer, after: Buffer) -> bool {
        if let Some(&reshaped) = self.shared.reshaped.get(&(before, after)) {
            return reshaped;
        }
        let reshaped = trees::reshapes(self.source(before), self.source(after));
        self.shared.reshaped.insert((before, after), reshaped);
        reshaped
    }

    /// Runs the rule at `seat` over `text`.
    fn run(&mut self, seat: usize, text: Buffer) -> Applied {
        let pipeline = &self.probes.singles[seat].pipeline;
        let walk = (self.probes.prints[seat], self.shared.texts[text.0]);
        let quiet = match self.shared.common.quiet.get(&walk) {
            Some(&quiet) => quiet,
            None => {
                let report = pipeline.settle_report(self.source(text));
                let quiet = report.editing.is_empty() && report.unlanded.is_empty();
                self.shared.common.quiet.insert(walk, quiet);
                quiet
            }
        };
        if quiet {
            return Applied::Same;
        }
        let source = self.source(text);
        match pipeline.format(source.clone()) {
            Ok(out) => match self.intern(&out) {
                written if written == text => Applied::Same,
                written => Applied::Changed(written),
            },
            Err(error) => Applied::Rejected(Rc::from(error.to_string())),
        }
    }

    /// The source of `text`, which the file holds or a run wrote.
    fn source(&self, text: Buffer) -> &Source {
        &self.shared.sources[text.0]
    }

    /// The text `buffer` holds.
    fn text(&self, buffer: Buffer) -> &str {
        self.source(buffer).text()
    }
}

/// One ordered rule pair's probes, built once per budget and shared
/// across the corpus.
struct Pair {
    /// Whether the registry declares the pair independent, so `folded`
    /// splices both rules into one buffer.
    declared: bool,
    /// The seat of `folded` among the folds of every budget at this
    /// target, shared by each fold with the same fingerprint.
    fold: usize,
    /// Both rules in one pipeline, under the sharing a run ships.
    folded: Pipeline,
    /// The fingerprint of `folded`.
    print: String,
    /// Whether a trip reruns the earlier rule once the later one lands
    /// edits, which [`reruns_of`] reads off the later rule's dependency
    /// column.
    reruns: bool,
    rules: [RuleId; 2],
    /// The seats in [`Probes::singles`] of the two rules as this pair
    /// constructs them.
    seats: [usize; 2],
    /// The pair spliced into one buffer whatever the registry
    /// declares, held for the agreement a pointed sweep reports and
    /// absent for every other run.
    spliced: Option<Pipeline>,
}

/// Every pipeline one budget's sweep runs, built once and shared across
/// the corpus rather than rebuilt per file.
struct Probes {
    /// The `code-line-length` and `target-version` clause every defect
    /// this budget files carries.
    budget: String,
    /// Whether the corpus is the fixture tree, over which each reported
    /// rule declaring `PRESERVES_TREE` as `false` fails unless one of its
    /// rewrites changes the tree.
    fixtures: bool,
    /// The seat of each of `singles` among the single-rule pipelines of
    /// every budget at this target, shared by each with the same rule
    /// and fingerprint.
    global: Vec<usize>,
    /// Every rule declaring `PRESERVES_TREE` in one pipeline, held where
    /// this run claims that subset against the rules it reports.
    joint: Option<Pipeline>,
    /// The seat of `joint` among the joint runs of every budget at this
    /// target, shared by each with the same fingerprint.
    joint_seat: usize,
    /// The seats in `singles` of each rule declaring `PRESERVES_TREE` as
    /// `false`, one for each construction a pair touching the rule gives it
    /// other than its solo seat. A sweep over the fixture tree runs each
    /// over every file for every rule the sweep reports.
    paired: BTreeMap<RuleId, BTreeSet<usize>>,
    /// The pairs this run probes, in registry order, narrowed by
    /// [`RULES_VAR`] and [`SHARD_VAR`].
    pairs: Vec<Pair>,
    /// The seat of each of `singles` among the single-rule pipelines of
    /// every budget at every target, shared by each with the same rule
    /// and fingerprint, whose settle walk reads no target.
    prints: Vec<usize>,
    /// The default pipeline at this budget, which reads each file the
    /// way the CLI does and passes over one its target refuses.
    reader: Pipeline,
    /// The rules whose solo verdict this run reports, narrowed the same
    /// way.
    reported: BTreeSet<RuleId>,
    /// Every distinct single-rule pipeline, one seat per rule and
    /// settings.
    singles: Vec<Single>,
    /// The seat in `singles` of each rule constructed alone.
    solo: BTreeMap<RuleId, usize>,
    /// The `target-version` this budget runs at, which a reproduction
    /// command names.
    target: Option<PythonVersion>,
    /// The `code-line-length` this budget runs at, which a reproduction
    /// command names.
    width: usize,
}

impl Probes {
    /// Builds every solo and ordered pair at `width` and `target`,
    /// ignoring the sweep's environment filters.
    fn build(width: usize, target: Option<PythonVersion>, fixtures: bool) -> Self {
        Self::scoped(width, target, fixtures, None, (0, 1), Claim::Touching)
    }

    /// Builds the command sweeping the subsets touching `rules` over
    /// `path` alone at this budget, or every subset where `rules` is empty.
    fn hit(&self, path: &Path, rules: &[RuleId]) -> Hit {
        let scope = if rules.is_empty() {
            String::new()
        } else {
            format!("{RULES_VAR}='{}' ", rules.iter().format(" "))
        };
        Hit {
            repro: Some(repro_command(
                "settle",
                path,
                &scope,
                self.target,
                self.width,
            )),
            ..Hit::default()
        }
    }

    /// The findings a sweep at this budget starts from, recording each
    /// reported rule declaring `PRESERVES_TREE` as `false` as having
    /// changed no tree until a rewrite shows otherwise, and nothing off
    /// the fixture tree.
    fn opening(&self) -> Findings {
        Findings {
            changing: self
                .reported
                .iter()
                .filter(|rule| self.fixtures && !preserves_tree(rule.as_str()))
                .map(|&rule| (rule, false))
                .collect(),
            ..Findings::default()
        }
    }

    /// Builds the solos and the ordered pairs at `width` and `target`,
    /// narrowed by `scope`, `share` of `shares`, and `claim`.
    fn scoped(
        width: usize,
        target: Option<PythonVersion>,
        fixtures: bool,
        scope: Option<&BTreeSet<RuleId>>,
        (share, shares): (usize, usize),
        claim: Claim,
    ) -> Self {
        let config = Config {
            code_line_length: NonZeroUsize::new(width),
            target_version: target,
            ..Config::default()
        };
        let in_scope = |rule: &RuleId| scope.is_none_or(|set| set.contains(rule));
        let mut singles = Vec::new();
        let mut seats = FxHashMap::default();
        let mut seat = |rule: RuleId, pipeline: Pipeline| -> usize {
            let print = pipeline.fingerprint();
            *seats.entry((rule, print.clone())).or_insert_with(|| {
                singles.push(Single {
                    pipeline,
                    print,
                    rule,
                });
                singles.len() - 1
            })
        };
        let solo: BTreeMap<RuleId, usize> = Pipeline::known_ids()
            .iter()
            .map(|&rule| {
                let [(_, alone)] = seated(&config, [rule]);
                (rule, seat(rule, alone))
            })
            .collect();
        let changing = |rule: &RuleId| !preserves_tree(rule.as_str());
        let paired = Pipeline::known_ids()
            .iter()
            .copied()
            .array_combinations()
            .filter(|pair: &[RuleId; 2]| fixtures && pair.iter().any(changing))
            .flat_map(|pair| seated(&config, pair))
            .filter(|(rule, _)| changing(rule))
            .map(|(rule, pipeline)| (rule, seat(rule, pipeline)))
            .filter(|(rule, at)| solo[rule] != *at)
            .into_grouping_map()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let pairs = Pipeline::known_ids()
            .iter()
            .copied()
            .array_combinations()
            .filter(|pair| claim.claims(pair, in_scope))
            .skip(share)
            .step_by(shares)
            .enumerate()
            .map(|(fold, pair @ [earlier, later])| {
                let [(_, first), (_, second)] = seated(&config, pair);
                let declared = independent(later.as_str(), earlier.as_str());
                let folded = subset(&config, &pair);
                Pair {
                    declared,
                    fold,
                    print: folded.fingerprint(),
                    folded,
                    reruns: reruns_of(&pair).is_some_and(|reruns| reruns[1].contains(&0)),
                    rules: pair,
                    seats: [seat(earlier, first), seat(later, second)],
                    spliced: (!declared && !fixtures)
                        .then(|| subset(&config, &pair).sharing(Sharing::Always)),
                }
            })
            .collect();
        let reported: BTreeSet<RuleId> = Pipeline::known_ids()
            .iter()
            .copied()
            .filter(in_scope)
            .skip(share)
            .step_by(shares)
            .collect();
        let preserving = Pipeline::known_ids()
            .iter()
            .copied()
            .filter(|rule| preserves_tree(rule.as_str()))
            .collect_vec();
        Self {
            budget: format!(
                "at `code-line-length` {width} with `target-version` {}",
                target_name(target)
            ),
            fixtures,
            global: (0..singles.len()).collect(),
            joint: claim
                .claims(&preserving, |rule| reported.contains(rule))
                .then(|| subset(&config, &preserving)),
            joint_seat: 0,
            paired,
            pairs,
            prints: (0..singles.len()).collect(),
            reader: Pipeline::with_defaults(&config),
            reported,
            singles,
            solo,
            target,
            width,
        }
    }

    /// Sweeps `files` at this budget, starting from the findings
    /// [`Probes::opening`] records, so [`Findings::kept`] lists a reported
    /// rule declaring `PRESERVES_TREE` as `false` that rewrites no file.
    fn sweep(&self, files: &[PathBuf]) -> Findings {
        let mut findings = self.opening();
        findings.absorb(swept(files, |path| probe_budgets(&[vec![self]], path)));
        findings
    }
}

/// Every run one file's sweep at one `target-version` makes, shared by
/// each budget at that target, since a pipeline matching another
/// budget's by fingerprint folds a buffer the same way.
#[derive(Default)]
struct Shared {
    /// Whether the fold at a [`Pair::fold`] seat over the first buffer
    /// writes the second.
    agreements: FxHashMap<(usize, Buffer, Buffer), bool>,
    common: Common,
    /// The run of a [`Probes::joint`] over a buffer, keyed by its
    /// [`Probes::joint_seat`].
    joints: FxHashMap<(usize, Buffer), Result<Buffer, Rc<str>>>,
    /// Whether a rewrite from the first buffer to the second changes
    /// the tree.
    reshaped: FxHashMap<(Buffer, Buffer), bool>,
    /// Every single-rule run, keyed by the rule's [`Probes::global`]
    /// seat and the buffer it ran over.
    runs: FxHashMap<(usize, Buffer), Applied>,
    /// The source of the file and of every buffer a run wrote, keyed by
    /// its text and seated by the [`Buffer`] naming it.
    sources: IndexMap<Box<str>, Source, FxBuildHasher>,
    /// The seat in [`Common::texts`] of each buffer's text.
    texts: Vec<usize>,
}

/// A rule run on its own, constructed against the selection its
/// pipeline resolved.
struct Single {
    pipeline: Pipeline,
    /// The fingerprint of `pipeline`.
    print: String,
    rule: RuleId,
}

/// How this run claims its pairs and its joint run, [`PAIRS_VAR`] naming
/// the shape and `touching` standing where it is absent.
fn claim() -> Claim {
    claim_of(setting(PAIRS_VAR).as_deref())
}

/// The claim `named` chooses, `touching` for anything else.
fn claim_of(named: Option<&str>) -> Claim {
    match named {
        Some("owned") => Claim::Owned,
        Some(other) if other != "touching" => {
            panic!("{PAIRS_VAR} takes `owned` or `touching`: {other}")
        }
        _ => Claim::Touching,
    }
}

/// The text `pipeline` folds `source` into.
fn folded_text(pipeline: &Pipeline, source: &Source) -> Result<String, PipelineError> {
    pipeline
        .format(source.clone())
        .map(|out| out.text().to_owned())
}

/// The budgets this run probes. A pointed corpus takes the shipped
/// default alone, holding its wall clock where it already sits, and
/// `PROSE_SETTLE_WIDTHS` names the set outright either way.
fn lengths() -> Vec<usize> {
    let pointed = pointed_corpus()
        .and(Config::default().code_line_length)
        .map(|length| vec![length.get()]);
    widths_or(pointed.as_deref().unwrap_or(WIDTHS))
}

/// Sweeps one corpus file across every subset it reaches. A rule that
/// fails alone is dropped from the pair sweep, whose every slot would
/// otherwise re-report that one defect, and a pair neither of whose
/// rules edits the file leaves it as it was.
fn probe(probes: &Probes, path: &Path, source: &Source, shared: Shared) -> (Findings, Shared) {
    let mut findings = Findings::default();
    let _slot = open_slot(format!("{} {}", path.display(), probes.budget));
    let (mut memo, text) = Memo::resume(probes, shared, source);
    let mut broken: BTreeSet<RuleId> = BTreeSet::new();
    for (&rule, &seat) in &probes.solo {
        let label = || format!("`{rule}` alone {}", probes.budget);
        let defect = match memo.apply(seat, text) {
            Applied::Same => continue,
            Applied::Rejected(error) => Some(format!("{} was rejected: {error}", label())),
            Applied::Changed(once) => {
                let left = memo.editing(&[seat], once);
                (!left.is_empty())
                    .then(|| format!("{} leaves {} editing", label(), render_slugs(&left)))
            }
        };
        if let Some(defect) = defect {
            broken.insert(rule);
            if probes.reported.contains(&rule) {
                findings
                    .unsettled
                    .record_hit(defect, path, probes.hit(path, &[rule]));
            }
        }
    }
    let solo = memo.runs.len();

    for probe in &probes.pairs {
        let (declared, pair @ [earlier, later], seats @ [first, second]) =
            (probe.declared, probe.rules, probe.seats);
        if broken.contains(&earlier) || broken.contains(&later) {
            continue;
        }
        let clause =
            |first: RuleId, then: RuleId| format!("`{first}` then `{then}` {}", probes.budget);
        let file = |tally: &mut Tally, defect: String| {
            tally.record_hit(defect, path, probes.hit(path, &pair));
        };
        let chained = memo.chain(seats, text);
        if verifying() {
            verify_pair(&mut memo, path, text, probe, &chained);
        }
        let tripped = chained.and_then(|forward| {
            memo.rerun(probe, text, forward)
                .map(|settled| (forward, settled))
        });
        let (forward, settled) = match tripped {
            Ok(tripped) => tripped,
            Err(error) => {
                file(
                    &mut findings.unsettled,
                    format!("{} was rejected: {error}", clause(earlier, later)),
                );
                continue;
            }
        };
        if forward == text {
            continue;
        }
        if memo.editing(&seats, text).len() == 2 {
            if declared {
                if !memo.agrees(probe, text, forward) {
                    file(
                        &mut findings.divergent,
                        format!(
                            "`{later}` spliced beside `{earlier}` differs from its chained run {}",
                            probes.budget
                        ),
                    );
                }
            } else if let Some(spliced) = &probe.spliced {
                findings.sharing.entry(pair).or_default().record(
                    spliced_matches(spliced, memo.source(text), memo.text(forward)),
                    path,
                );
            }
        }
        let left = memo.editing(&seats, settled);
        if !left.is_empty() {
            file(
                &mut findings.unsettled,
                format!(
                    "{} leaves {} editing",
                    clause(earlier, later),
                    render_slugs(&left)
                ),
            );
            continue;
        }
        if runs_behind(later.as_str(), earlier.as_str()) {
            continue;
        }
        let reversed = match memo.chain([second, first], text) {
            Ok(reversed) => reversed,
            Err(error) => {
                file(
                    &mut findings.unsettled,
                    format!("{} was rejected: {error}", clause(later, earlier)),
                );
                continue;
            }
        };
        if memo.editing(&seats, reversed).is_empty() {
            continue;
        }
        file(
            &mut findings.undeclared,
            format!(
                "`{later}` settles only behind `{earlier}` {}",
                probes.budget
            ),
        );
    }
    if probes.fixtures {
        for &seat in probes
            .reported
            .iter()
            .filter_map(|rule| probes.paired.get(rule))
            .flatten()
        {
            memo.apply(seat, text);
        }
    }
    check_trees(probes, &mut memo, solo, text, path, &mut findings);
    (findings, memo.shared)
}

/// Sweeps the file at `path` at every budget in `groups`, each group
/// holding the budgets of one `target-version`, reading it once per
/// target the way the CLI does. A run a pipeline makes is shared with
/// every budget at its target whose pipeline matches it, and a settle
/// walk with every budget at any target. A budget whose reader refuses
/// the file passes over it.
fn probe_budgets(groups: &[Vec<&Probes>], path: &Path) -> Findings {
    let mut findings = Findings::default();
    let mut common = Common::default();
    for group in groups {
        let (found, held) = probe_target(group, path, common);
        findings.absorb(found);
        common = held;
    }
    findings
}

/// Sweeps the file at `path` at every budget in `group`, which share one
/// `target-version`, as [`probe_budgets`] sets out, carrying `common`.
fn probe_target(group: &[&Probes], path: &Path, common: Common) -> (Findings, Common) {
    let mut findings = Findings::default();
    let mut shared = Shared {
        common,
        ..Shared::default()
    };
    let first = group.first().map(|probes| probes.reader.read_path(path));
    for probes in group {
        let read = match &first {
            Some(Ok(Some(source))) => {
                Some(source.clone()).filter(|source| probes.reader.refusal(source).is_none())
            }
            Some(Ok(None)) => probes.reader.read_path(path).ok().flatten(),
            _ => None,
        };
        let Some(source) = read else {
            findings.skipped.insert(path.display().to_string());
            continue;
        };
        let (found, held) = probe(probes, path, &source, shared);
        findings.absorb(found);
        shared = held;
    }
    (findings, shared.common)
}

/// The probes one budget builds over the fixture tree, at the shipped
/// default width and `target-version` 3.14.
#[fixture]
fn probes() -> Probes {
    Probes::build(88, Some(PythonVersion::PY314), true)
}

/// Parses `slug` into the rule it names.
fn rule(slug: &str) -> RuleId {
    slug.parse().expect("a registered slug")
}

/// The rules [`RULES_VAR`] names, `None` for every rule when it is
/// absent or blank.
fn scope() -> Option<BTreeSet<RuleId>> {
    scope_of(setting(RULES_VAR).as_deref())
}

/// The rules `named` lists, separated by spaces or commas.
fn scope_of(named: Option<&str>) -> Option<BTreeSet<RuleId>> {
    let parse = |slug: &str| {
        slug.parse::<RuleId>()
            .unwrap_or_else(|_| panic!("{RULES_VAR} names an unknown rule: {slug}"))
    };
    named.map(|named| env_list_of(named, parse).into_iter().collect())
}

/// The single-rule pipelines a selection of exactly `N` rules splits
/// into, each rule as that selection constructed it.
fn seated<const N: usize>(config: &Config, rules: [RuleId; N]) -> [(RuleId, Pipeline); N] {
    subset(config, &rules)
        .split()
        .try_into()
        .ok()
        .expect("invariant: a selection of N rules splits into N pipelines")
}

/// The zero-based share and the share count [`SHARD_VAR`] names, the
/// whole set when it is absent or blank.
fn shard() -> (usize, usize) {
    shard_of(setting(SHARD_VAR).as_deref())
}

/// The zero-based share and the share count `spec` names as `k/n`, the
/// whole set for no spec.
fn shard_of(spec: Option<&str>) -> (usize, usize) {
    let Some(spec) = spec else {
        return (0, 1);
    };
    let parsed = spec
        .split_once('/')
        .and_then(|(k, n)| k.parse::<usize>().ok().zip(n.parse::<usize>().ok()))
        .filter(|&(k, n)| k >= 1 && k <= n);
    let (k, n) =
        parsed.unwrap_or_else(|| panic!("{SHARD_VAR} takes `k/n` with 1 <= k <= n: {spec}"));
    (k - 1, n)
}

/// Groups `built` by `target-version`, seating every single-rule
/// pipeline and every pair's fold among those of its group, and every
/// single-rule settle walk among those of every group, so two budgets
/// whose pipelines match by fingerprint share each run.
fn share_seats(built: Vec<Probes>) -> Vec<Vec<Probes>> {
    fn seat<K: Eq + Hash>(seats: &mut FxHashMap<K, usize>, key: K) -> usize {
        let next = seats.len();
        *seats.entry(key).or_insert(next)
    }
    let mut groups: Vec<Vec<Probes>> = Vec::new();
    for probes in built {
        match groups
            .iter_mut()
            .find(|group| group[0].target == probes.target)
        {
            Some(group) => group.push(probes),
            None => groups.push(vec![probes]),
        }
    }
    let (mut prints, mut globals, mut folds, mut joints) = Default::default();
    for probes in groups.iter_mut().flatten() {
        let target = probes.target;
        let (seated, global) = probes
            .singles
            .iter()
            .map(|single| {
                (
                    seat(&mut prints, (single.rule, single.print.clone())),
                    seat(&mut globals, (target, single.rule, single.print.clone())),
                )
            })
            .unzip();
        (probes.prints, probes.global) = (seated, global);
        for pair in &mut probes.pairs {
            pair.fold = seat(&mut folds, (target, pair.print.clone()));
        }
        if let Some(joint) = &probes.joint {
            probes.joint_seat = seat(&mut joints, (target, joint.fingerprint()));
        }
    }
    groups
}

/// True where `spliced` leaves `source` as the `chained` run did, a run
/// `spliced` rejects counting as a divergence.
fn spliced_matches(spliced: &Pipeline, source: &Source, chained: &str) -> bool {
    matches!(folded_text(spliced, source), Ok(out) if out == chained)
}

/// Folds `probe`'s pair over `text` and panics where the fold's text or
/// its still-editing set differs from the `chained` single-rule runs.
fn verify_pair(
    memo: &mut Memo,
    path: &Path,
    text: Buffer,
    probe: &Pair,
    chained: &Result<Buffer, Rc<str>>,
) {
    let (folded, [earlier, later], seats) = (&probe.folded, probe.rules, probe.seats);
    let old = folded_text(folded, memo.source(text));
    match (chained, old) {
        (Ok(new), Ok(old)) => assert!(
            memo.text(*new) == old,
            "forward text differs for `{earlier}` then `{later}` on {}:\n{}",
            path.display(),
            prose_harness::unified_diff(&old, memo.text(*new)),
        ),
        (Err(_), Err(_)) => {}
        (new, old) => panic!(
            "forward verdict differs for `{earlier}` then `{later}` on {}: chained {} vs folded {}",
            path.display(),
            new.is_ok(),
            old.is_ok(),
        ),
    }
    if let Ok(new) = *chained {
        assert_eq!(
            folded.unsettled(memo.source(new)),
            memo.editing(&seats, new),
            "still-editing set differs for `{earlier}` then `{later}` on {}",
            path.display()
        );
    }
    note_verified();
}

#[rstest]
#[case::the_later_file_sorting_first(Some("b.py"), Some("a.py"), Some("a.py"))]
#[case::the_earlier_file_sorting_first(Some("a.py"), Some("b.py"), Some("a.py"))]
#[case::no_file_held_beside_one(None, Some("b.py"), Some("b.py"))]
#[case::a_file_held_beside_none(Some("b.py"), None, Some("b.py"))]
fn agreement_absorb_holds_the_example_sorting_first(
    #[case] held: Option<&str>,
    #[case] other: Option<&str>,
    #[case] example: Option<&str>,
) {
    let mut agreement = Agreement {
        example: held.map(str::to_owned),
        ..Agreement::default()
    };

    agreement.absorb(Agreement {
        example: other.map(str::to_owned),
        ..Agreement::default()
    });

    assert_eq!(agreement.example.as_deref(), example);
}

#[rstest]
#[case::reflow_collections("reflow-collections")]
#[case::reflow_signatures("reflow-signatures")]
fn build_seats_each_changing_rule_as_its_pairs_construct_it_apart_from_its_solo(
    probes: Probes,
    #[case] slug: &str,
) {
    let rule = rule(slug);

    let seats = &probes.paired[&rule];

    assert!(!seats.contains(&probes.solo[&rule]));
    assert_eq!(
        seats
            .iter()
            .map(|&seat| probes.singles[seat].rule)
            .collect::<BTreeSet<_>>(),
        BTreeSet::from([rule]),
    );
}

#[rstest]
fn build_seats_no_rule_declaring_preserves_tree_beyond_its_solo(probes: Probes) {
    let preserving = probes
        .paired
        .keys()
        .filter(|rule| preserves_tree(rule.as_str()))
        .collect_vec();

    assert_eq!(preserving, Vec::<&RuleId>::new());
}

#[rstest]
#[case(None, Claim::Touching)]
#[case(Some("touching"), Claim::Touching)]
#[case(Some("owned"), Claim::Owned)]
fn claim_of_reads_each_shape_touching_by_default(
    #[case] named: Option<&str>,
    #[case] claim: Claim,
) {
    assert_eq!(claim_of(named), claim);
}

#[rstest]
#[should_panic(expected = "takes `owned` or `touching`")]
fn claim_of_rejects_an_unknown_shape(#[values("both", "Owned", "OWNED")] named: &str) {
    let _ = claim_of(Some(named));
}

#[rstest]
#[case::owned_where_it_holds_the_first(Claim::Owned, &["align-equals"], true)]
#[case::owned_where_it_holds_only_a_later_one(Claim::Owned, &["band-constants"], false)]
#[case::touching_where_it_holds_any(Claim::Touching, &["band-constants"], true)]
#[case::touching_where_it_holds_none(Claim::Touching, &[], false)]
fn claims_reads_the_first_rule_when_owned_and_any_when_touching(
    #[case] claim: Claim,
    #[case] held: &[&str],
    #[case] claimed: bool,
) {
    let rules = [rule("align-equals"), rule("band-constants")];
    let held: BTreeSet<RuleId> = held.iter().copied().map(rule).collect();

    assert_eq!(claim.claims(&rules, |rule| held.contains(rule)), claimed);
}

#[test]
#[cfg_attr(coverage, ignore = "the sweep runs uninstrumented in its own row")]
fn every_rule_subset_settles_declares_its_seating_and_keeps_its_declared_tree() {
    let files = corpus();
    let lengths = lengths();
    let targets = targets_or(TARGETS);
    let fixtures = pointed_corpus().is_none();
    let scope = scope();
    let shard = shard();
    let claim = claim();
    let budgets = targets
        .iter()
        .cartesian_product(&lengths)
        .map(|(&target, &length)| (target, length))
        .collect_vec();
    let built = swept(&budgets, |&(target, length)| {
        let probes = Probes::scoped(length, target, fixtures, scope.as_ref(), shard, claim);
        eprintln!(
            "{} single-rule pipelines serve {} solos and {} pairs at width {length} with \
             `target-version` {}",
            probes.singles.len(),
            probes.solo.len(),
            probes.pairs.len(),
            target_name(target),
        );
        Built(vec![probes])
    })
    .0;
    let groups = share_seats(built);
    let mut findings =
        groups
            .iter()
            .flatten()
            .map(Probes::opening)
            .fold(Findings::default(), |mut held, next| {
                held.absorb(next);
                held
            });
    let groups = groups
        .iter()
        .map(|group| group.iter().collect_vec())
        .collect_vec();
    let mut order = files.clone();
    order.sort_by_cached_key(|path| Reverse(fs::metadata(path).map_or(0, |meta| meta.len())));
    findings.absorb(swept(&order, |path| probe_budgets(&groups, path)));
    report_verified("chained pairs against the two-rule fold");
    if !fixtures {
        eprintln!("{}", findings.render_sharing());
    }
    let unread = unread(findings.skipped.len(), files.len(), "probe");
    let report = format!(
        "{}{}{}{}{}",
        findings.unsettled.render("unsettled subsets"),
        findings.undeclared.render("undeclared seatings"),
        findings
            .divergent
            .render("declared independence the chained run contradicts"),
        findings
            .reshaped
            .render("rewrites that change the tree their rules declare they keep"),
        findings.render_kept(),
    );
    assert!(
        report.is_empty(),
        "{} distinct defects across the corpus's {} files{unread}, swept at \
         `code-line-length` {} with `target-version` {}:{report}",
        findings.total(),
        files.len(),
        lengths.iter().format(", "),
        target_names(&targets),
    );
}

#[test]
fn findings_absorb_reads_a_rule_as_reshaping_where_any_run_did() {
    let mut held = Findings {
        changing: BTreeMap::from([
            (rule("band-constants"), false),
            (rule("reflow-calls"), true),
        ]),
        ..Findings::default()
    };

    held.absorb(Findings {
        changing: BTreeMap::from([
            (rule("band-constants"), true),
            (rule("reflow-calls"), false),
        ]),
        ..Findings::default()
    });

    assert_eq!(
        held.changing,
        BTreeMap::from([(rule("band-constants"), true), (rule("reflow-calls"), true)]),
    );
}

#[rstest]
#[case(
    &[],
    "PROSE_SETTLE_CORPUS=a.py PROSE_SETTLE_TARGETS=3.14 PROSE_SETTLE_WIDTHS=88 cargo test --test settle",
)]
#[case(
    &["align-equals"],
    "PROSE_SETTLE_CORPUS=a.py PROSE_SETTLE_RULES='align-equals' PROSE_SETTLE_TARGETS=3.14 PROSE_SETTLE_WIDTHS=88 cargo test --test settle",
)]
fn hit_scopes_its_command_to_the_rules_it_names(
    probes: Probes,
    #[case] slugs: &[&str],
    #[case] command: &str,
) {
    let rules = slugs.iter().copied().map(rule).collect_vec();

    let hit = probes.hit(Path::new("a.py"), &rules);

    assert_eq!(hit.repro.as_deref(), Some(command));
}

#[rstest]
fn memo_agrees_reads_each_fold_apart_over_one_text(probes: Probes) {
    let config = Config {
        target_version: Some(PythonVersion::PY314),
        ..Config::default()
    };
    let fold = |fold: usize, slug: &str| Pair {
        declared: true,
        fold,
        folded: subset(&config, &[rule(slug)]),
        print: String::new(),
        reruns: false,
        rules: [rule(slug), rule(slug)],
        seats: [0, 0],
        spliced: None,
    };
    let (aligning, idle) = (
        fold(0, "align-equals"),
        fold(1, "normalize-comment-spacing"),
    );
    let source: Source = "x=1\nlonger = 2\n".parse().expect("the case parses");
    let (mut memo, text) = Memo::new(&probes, &source);
    let aligned = aligning
        .folded
        .format(source.clone())
        .expect("the fold runs");
    let forward = memo.intern(&aligned);
    assert_ne!(forward, text);

    assert!(memo.agrees(&aligning, text, forward));
    assert!(!memo.agrees(&idle, text, forward));
}

#[rstest]
#[case::over_the_fixture_tree(true, &["reflow-calls"])]
#[case::over_a_pointed_corpus(false, &[])]
fn opening_holds_each_reported_changing_rule_unchanged_over_the_fixture_tree(
    mut probes: Probes,
    #[case] fixtures: bool,
    #[case] held: &[&str],
) {
    probes.fixtures = fixtures;
    probes.reported = BTreeSet::from([rule("align-equals"), rule("reflow-calls")]);

    assert_eq!(
        probes.opening().changing,
        held.iter().map(|&slug| (rule(slug), false)).collect(),
    );
}

#[rstest]
fn probe_target_passes_over_a_file_a_later_budgets_reader_refuses(mut probes: Probes) {
    probes.pairs.clear();
    let mut refusing = Probes::build(88, Some(PythonVersion::PY314), true);
    refusing.pairs.clear();
    refusing.reader = Pipeline::with_defaults(&Config {
        target_version: Some(PythonVersion::PY38),
        ..Config::default()
    });
    let fixture =
        Path::new(FIXTURES).join("align_match_case/wide_or_pattern_drops_from_run/input.py");

    let (findings, _) = probe_target(&[&probes, &refusing], &fixture, Common::default());

    assert_eq!(
        findings.skipped,
        BTreeSet::from([fixture.display().to_string()])
    );
}

#[rstest]
fn probe_target_settles_a_pair_only_where_the_earlier_rule_reruns_behind_the_later(
    #[values(40, 48, 50)] width: usize,
    #[values(true, false)] reruns: bool,
) {
    let pair = [rule("reflow-calls"), rule("reflow-collections")];
    let scope = BTreeSet::from([pair[0]]);
    let mut probes = Probes::scoped(
        width,
        Some(PythonVersion::PY314),
        true,
        Some(&scope),
        (0, 1),
        Claim::Owned,
    );
    probes.pairs.retain(|probed| probed.rules == pair);
    let [probed] = probes.pairs.as_mut_slice() else {
        panic!("the build holds `{}` then `{}`", pair[0], pair[1]);
    };
    probed.reruns &= reruns;
    probes.reported = BTreeSet::from(pair);
    let fixture = Path::new(FIXTURES)
        .join("reflow_calls/call_raised_by_a_collection_join_explodes_in_one_trip/input.py");

    let (findings, _) = probe_target(&[&probes], &fixture, Common::default());

    assert_eq!(findings.unsettled.is_empty(), reruns);
}

#[test]
fn render_kept_lists_each_rule_no_rewrite_shows_changing_a_tree() {
    let findings = Findings {
        changing: BTreeMap::from([
            (rule("band-constants"), true),
            (rule("reflow-calls"), false),
        ]),
        ..Findings::default()
    };

    assert_eq!(
        findings.render_kept(),
        "\nrules declaring `PRESERVES_TREE` as `false` that no rewrite shows changing a tree (1):\n  `reflow-calls`",
    );
    assert!(Findings::default().render_kept().is_empty());
}

#[test]
fn scope_of_answers_every_rule_for_no_setting() {
    assert!(scope_of(None).is_none());
}

#[rstest]
#[case("align-equals band-constants")]
#[case("align-equals,band-constants")]
#[case("align-equals, band-constants")]
fn scope_of_splits_on_spaces_and_commas(#[case] named: &str) {
    let named = scope_of(Some(named)).expect("a named set scopes the sweep");

    assert_eq!(
        named,
        BTreeSet::from([rule("align-equals"), rule("band-constants")])
    );
}

#[rstest]
#[case(None, (0, 1))]
#[case(Some("1/1"), (0, 1))]
#[case(Some("2/3"), (1, 3))]
#[case(Some("3/3"), (2, 3))]
fn shard_of_counts_its_share_from_one(#[case] spec: Option<&str>, #[case] share: (usize, usize)) {
    assert_eq!(shard_of(spec), share);
}

#[rstest]
#[case("0/3")]
#[case("4/3")]
#[case("2")]
#[case("k/n")]
#[should_panic(expected = "takes `k/n`")]
fn shard_of_rejects_a_share_outside_one_through_n(#[case] spec: &str) {
    let _ = shard_of(Some(spec));
}

#[test]
fn share_seats_gives_budgets_at_one_target_the_same_seats_for_the_same_pipelines() {
    let built = vec![
        Probes::build(88, Some(PythonVersion::PY314), true),
        Probes::build(88, Some(PythonVersion::PY314), true),
    ];

    let groups = share_seats(built);

    let [group] = groups.as_slice() else {
        panic!("one target builds one group");
    };
    assert_eq!(group[0].global, group[1].global);
    assert_eq!(group[0].joint_seat, group[1].joint_seat);
    assert_eq!(group[0].prints, group[1].prints);
    assert_eq!(
        group[0].pairs.iter().map(|pair| pair.fold).collect_vec(),
        group[1].pairs.iter().map(|pair| pair.fold).collect_vec(),
    );
}

#[rstest]
fn sweep_holds_a_changing_rule_that_rewrites_no_file_as_kept(mut probes: Probes) {
    probes.reported = BTreeSet::from([rule("reflow-calls")]);

    let findings = probes.sweep(&[]);

    assert_eq!(findings.kept().collect_vec(), [&rule("reflow-calls")]);
}

#[rstest]
fn sweep_reads_a_changing_rule_over_a_seat_only_a_pair_in_another_share_constructs(
    mut probes: Probes,
) {
    probes.pairs.clear();
    probes.reported = BTreeSet::from([rule("reflow-signatures")]);
    let fixture =
        Path::new(FIXTURES).join("reflow_signatures/default_call_takes_keyword_form/input.py");

    let findings = probes.sweep(&[fixture]);

    assert_eq!(findings.kept().count(), 0);
}
