//! Corpus sweep at every configured line length: the text one trip
//! through the rules writes leaves no rule rewriting it and no reported
//! fix unapplied, so a file taking a second editing trip fails the sweep.
//! [`Pipeline::settle_report`] reads both defects off one walk over
//! every file's output. A run that panics or is rejected is recorded
//! against its file rather than ending the sweep, and a file passing
//! `BUDGET` stops the sweep and names itself. Each width in [`WIDTHS`]
//! runs once per axis in [`Axis::ALL`] and per `target-version` in
//! [`TARGETS`], one budget varied and the rest at their defaults.

use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    num::NonZeroUsize,
    panic::{self, AssertUnwindSafe},
    path::Path,
    sync::{Mutex, PoisonError},
};

use indexmap::IndexSet;
use itertools::{Itertools, iproduct};
use prose::{
    config::Config,
    diagnostics::Severity,
    pipeline::{Pipeline, PipelineError, SettleReport},
    rules::{RuleId, render_slugs},
    source::{Source, Target},
};
use prose_harness::{
    Absorbing, Hit, TARGETS, Tally, WIDTHS, corpus, env_list, excerpt, note_verified, open_slot,
    report_verified, repro_command, swept, target_name, target_names, targets_or, unread,
    verifying, widths_or,
};
use ruff_python_ast::PythonVersion;
use rustc_hash::{FxBuildHasher, FxHashMap};

/// The environment variable narrowing the axes by name.
const AXES_VAR: &str = "PROSE_SETTLE_AXES";

#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

thread_local! {
    /// The defect line the silent hook last rendered for a panic, read
    /// back by the probe that caught it.
    static PANIC: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// The budget an axis varies at each width, every other budget held at
/// its default.
#[derive(Clone, Copy)]
enum Axis {
    /// `code_line_length` varied.
    Code,
    /// `docstring_line_length` varied.
    Docstring,
    /// `code_line_length` varied with `import_line_length` unset, so
    /// the import budget falls back to the varied code budget.
    Fallback,
    /// `import_line_length` varied.
    Import,
}

impl Axis {
    /// Every axis the sweep crosses with each width absent [`AXES_VAR`],
    /// each varying the budget it names.
    const ALL: [Self; 4] = [Self::Code, Self::Docstring, Self::Fallback, Self::Import];

    /// The `shipped` configuration with this axis's budget at `width`.
    fn config(self, width: usize, shipped: &Config) -> Config {
        let budget = NonZeroUsize::new(width);
        match self {
            Self::Code => Config {
                code_line_length: budget,
                ..shipped.clone()
            },
            Self::Docstring => Config {
                docstring_line_length: budget,
                ..shipped.clone()
            },
            Self::Fallback => Config {
                code_line_length: budget,
                import_line_length: None,
                ..shipped.clone()
            },
            Self::Import => Config {
                import_line_length: budget,
                ..shipped.clone()
            },
        }
    }

    /// The phrase naming this axis ahead of a width.
    fn label(self) -> &'static str {
        match self {
            Self::Code => "code width",
            Self::Docstring => "docstring width",
            Self::Fallback => "code width (import-line-length unset)",
            Self::Import => "import width",
        }
    }

    /// The [`AXES_VAR`] token naming this axis.
    fn name(self) -> &'static str {
        match self {
            Self::Code => "code",
            Self::Docstring => "docstring",
            Self::Fallback => "fallback",
            Self::Import => "import",
        }
    }
}

/// The defects one width's pass over the corpus found.
#[derive(Default)]
struct Findings {
    /// Slice folds this pass ran over a file it could read.
    folded: usize,
    /// Runs that panicked, keyed by the message.
    panicked: Tally,
    /// Runs the pipeline rejected.
    rejected: Tally,
    /// Files the corpus held that the sweep could not read.
    skipped: usize,
    /// Outputs carrying a reported fix the run never applied.
    unapplied: Tally,
    /// Outputs a rule still rewrites.
    unsettled: Tally,
}

impl Findings {
    fn total(&self) -> usize {
        self.panicked.len() + self.rejected.len() + self.unapplied.len() + self.unsettled.len()
    }
}

impl Absorbing for Findings {
    fn absorb(&mut self, other: Self) {
        self.folded += other.folded;
        self.panicked.absorb(other.panicked);
        self.rejected.absorb(other.rejected);
        self.skipped += other.skipped;
        self.unapplied.absorb(other.unapplied);
        self.unsettled.absorb(other.unsettled);
    }
}

/// Every slice one sweep runs, with the checkpoint depths each must
/// record for the slices resuming behind it.
struct Plan {
    children: Vec<Vec<usize>>,
    roots: Vec<usize>,
    /// Every distinct single-rule pipeline the slices carry, one per
    /// target and rule fingerprint, which [`Slice::singles`] seats.
    singles: Vec<Pipeline>,
    slices: Vec<Slice>,
    stops: Vec<Vec<usize>>,
}

impl Plan {
    /// Builds the slices `targets`, `axes`, and `widths` cross, the
    /// `code` axis leading within each target so a budget-narrowed slice
    /// finds its trunk. A pipeline matching an earlier one at the same
    /// target drops as a duplicate, every other slice attaches behind the
    /// earliest earlier slice at its target sharing its longest run of
    /// leading seat fingerprints, and the slice matching the shipped
    /// default at its target keeps the lint pass.
    fn build(targets: &[Option<PythonVersion>], axes: &[Axis], widths: &[usize]) -> Self {
        let mut slices: Vec<Slice> = Vec::new();
        let mut singles = Vec::new();
        let mut seats = FxHashMap::default();
        for (at, &target) in targets.iter().enumerate() {
            let shipped = Config {
                target_version: target,
                ..Config::default()
            };
            let default_print = Pipeline::with_defaults(&shipped).fingerprint();
            let first = slices.len();
            for (&axis, &width) in iproduct!(axes, widths) {
                let config = axis.config(width, &shipped);
                let pipeline = Pipeline::with_defaults(&config).trips(1);
                let prints = pipeline.fingerprints();
                let peers = &slices[first..];
                if peers.iter().any(|held| held.prints == prints) {
                    continue;
                }
                let mut cut = 0;
                let mut parent = None;
                for (seat, held) in peers.iter().enumerate() {
                    let shared = held
                        .prints
                        .iter()
                        .zip(&prints)
                        .take_while(|(a, b)| a == b)
                        .count();
                    if shared > cut {
                        cut = shared;
                        parent = Some(first + seat);
                    }
                }
                debug_assert!(
                    parent.is_none_or(|seat| slices[seat].cut < cut),
                    "invariant: a slice resumes behind its parent's own entry",
                );
                let alone = Pipeline::with_defaults(&config).trips(1).split();
                let seated = prints
                    .iter()
                    .zip(alone)
                    .map(|(print, (_, single))| {
                        *seats.entry((at, print.clone())).or_insert_with(|| {
                            singles.push(single);
                            singles.len() - 1
                        })
                    })
                    .collect();
                slices.push(Slice {
                    axis,
                    cut,
                    lint: pipeline.fingerprint() == default_print,
                    parent,
                    pipeline,
                    prints,
                    singles: seated,
                    target,
                    width,
                });
            }
        }
        let mut stops = vec![BTreeSet::new(); slices.len()];
        let mut children = vec![Vec::new(); slices.len()];
        for (seat, slice) in slices.iter().enumerate() {
            if let Some(parent) = slice.parent {
                stops[parent].insert(slice.cut);
                children[parent].push(seat);
            }
        }
        Self {
            children,
            roots: (0..slices.len())
                .filter(|&seat| slices[seat].parent.is_none())
                .collect(),
            singles,
            stops: stops
                .into_iter()
                .map(|depths| depths.into_iter().collect())
                .collect(),
            slices,
        }
    }
}

/// Each single-rule settle walk one file's sweep makes, keyed by the
/// rule's seat in [`Plan::singles`] and the text it walked, shared by
/// every slice whose fold writes that text, since a settle walk reads
/// each rule apart from the rest.
#[derive(Default)]
struct Reports(Mutex<Walks>);

impl Reports {
    /// The settle report `slice`'s pipeline reads off `formatted`, each
    /// rule's part walked once per text.
    fn read(&self, plan: &Plan, slice: &Slice, formatted: &Source) -> SettleReport {
        let text = formatted.text();
        let (at, missing) = {
            let mut held = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            let Walks { texts, walks } = &mut *held;
            let at = texts
                .get_index_of(text)
                .unwrap_or_else(|| texts.insert_full(Box::from(text)).0);
            let missing = slice
                .singles
                .iter()
                .copied()
                .filter(|&seat| !walks.contains_key(&(seat, at)))
                .collect_vec();
            (at, missing)
        };
        let walked = missing
            .into_iter()
            .map(|seat| ((seat, at), plan.singles[seat].settle_report(formatted)))
            .collect_vec();
        let mut held = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let walks = &mut held.walks;
        walks.extend(walked);
        let mut report = SettleReport::default();
        for seat in &slice.singles {
            let part = &walks[&(*seat, at)];
            report.editing.extend(&part.editing);
            report.unlanded.extend(&part.unlanded);
            if report.witness.is_none() {
                report.witness.clone_from(&part.witness);
            }
        }
        report
    }
}

/// One fold of the sweep, entered behind the `cut` leading seats of
/// `parent`'s fold where one exists.
struct Slice {
    axis: Axis,
    cut: usize,
    lint: bool,
    parent: Option<usize>,
    pipeline: Pipeline,
    prints: Vec<String>,
    /// The seat in [`Plan::singles`] of each rule `pipeline` carries, in
    /// its order.
    singles: Vec<usize>,
    target: Option<PythonVersion>,
    width: usize,
}

impl Slice {
    /// The phrase a finding and an `open_slot` label name this slice by.
    fn clause(&self) -> String {
        format!("{} {}", self.label(), self.width)
    }

    /// The phrase naming this slice's target and axis ahead of its width.
    fn label(&self) -> String {
        format!(
            "`target-version` {}, {}",
            target_name(self.target),
            self.axis.label()
        )
    }

    /// The command sweeping `path` alone through this slice.
    fn repro(&self, path: &Path) -> String {
        let narrowing = format!("{AXES_VAR}={} ", self.axis.name());
        repro_command("corpus", path, &narrowing, self.target, self.width)
    }
}

/// The texts and walks [`Reports`] holds behind its lock.
#[derive(Default)]
struct Walks {
    /// Every distinct text a slice's fold wrote.
    texts: IndexSet<Box<str>, FxBuildHasher>,
    /// Each walk, keyed by the rule's seat and the text's seat.
    walks: FxHashMap<(usize, usize), SettleReport>,
}

/// The axes this run sweeps, [`AXES_VAR`] narrowing [`Axis::ALL`] as a
/// space-separated list of `code`, `docstring`, `import`, and
/// `fallback`.
fn axes() -> Vec<Axis> {
    env_list(AXES_VAR, &Axis::ALL, |name| {
        *Axis::ALL
            .iter()
            .find(|axis| axis.name() == name)
            .unwrap_or_else(|| panic!("{AXES_VAR} names an unknown axis: {name}"))
    })
}

/// Runs the fold of the slice at `seat` over `entry` from seat `from`,
/// records the stop texts its dependents resume from, and files what
/// the output leaves behind, the run wrapped so a panic files against
/// the file it read. Returns the recorded stops, `None` where the fold
/// failed.
fn probe(
    plan: &Plan,
    seat: usize,
    reports: &Reports,
    entry: Source,
    from: usize,
    path: &Path,
    findings: &mut Findings,
) -> Option<BTreeMap<usize, String>> {
    let (slice, stops) = (&plan.slices[seat], &plan.stops[seat]);
    let hit = |detail: Option<String>| Hit {
        clause: Some((slice.label(), slice.width)),
        detail,
        repro: Some(slice.repro(path)),
    };
    let slot = open_slot(format!("{} at {}", path.display(), slice.clause()));
    let recorded = RefCell::new(BTreeMap::new());
    let ran = panic::catch_unwind(AssertUnwindSafe(|| {
        let mut current = entry;
        let mut opened = from;
        for &stop in stops {
            current = slice.pipeline.format_span(current, opened..stop)?;
            recorded
                .borrow_mut()
                .insert(stop, current.text().to_owned());
            opened = stop;
        }
        let formatted = slice
            .pipeline
            .format_span(current, opened..slice.prints.len())?;
        if slice.lint {
            let _ = slice.pipeline.diagnose(&formatted);
        }
        let report = reports.read(plan, slice, &formatted);
        Ok::<_, PipelineError>((formatted, report))
    }));
    drop(slot);
    let Ok(outcome) = ran else {
        let defect = PANIC
            .with(RefCell::take)
            .unwrap_or_else(|| "the run panicked".to_owned());
        findings.panicked.record_hit(defect, path, hit(None));
        return None;
    };
    let (
        formatted,
        SettleReport {
            editing,
            unlanded,
            witness,
        },
    ) = match outcome {
        Ok(pair) => pair,
        Err(error) => {
            findings
                .rejected
                .record_hit(format!("the run was rejected: {error}"), path, hit(None));
            return None;
        }
    };
    if verifying() {
        verify_resumed(slice, &formatted, path);
        verify_unlanded(&slice.pipeline, &formatted, &editing, &unlanded, path);
    }
    if !editing.is_empty() {
        let detail = witness.map(|(rule, second)| {
            excerpt(
                "formatted",
                &format!("`{rule}` on a second pass"),
                formatted.text(),
                &second,
                ..,
            )
        });
        findings.unsettled.record_hit(
            format!("{} rewrites the output", render_slugs(&editing)),
            path,
            hit(detail),
        );
    }
    if !unlanded.is_empty() {
        findings.unapplied.record_hit(
            format!(
                "{} reports a fix the output never took",
                render_slugs(&unlanded)
            ),
            path,
            hit(None),
        );
    }
    Some(recorded.into_inner())
}

/// Folds the slice at `seat` over the file at `path`, then each slice
/// resuming behind it in parallel, once its recorded text exists. A
/// slice whose parent failed folds from the top on its own.
fn fold(
    plan: &Plan,
    seat: usize,
    path: &Path,
    read: &FxHashMap<Target, Option<Source>>,
    reports: &Reports,
    parent: Option<&BTreeMap<usize, String>>,
) -> Findings {
    let slice = &plan.slices[seat];
    let Some(source) = &read[&slice.pipeline.target()] else {
        return Findings::default();
    };
    let (entry, from) = match parent {
        Some(stops) => (
            Source::parse_named(stops[&slice.cut].clone(), &path.display().to_string())
                .expect("invariant: a recorded checkpoint reparses"),
            slice.cut,
        ),
        None => (source.clone(), 0),
    };
    let mut findings = Findings {
        folded: 1,
        ..Findings::default()
    };
    let recorded = probe(plan, seat, reports, entry, from, path, &mut findings);
    findings.absorb(swept(&plan.children[seat], |&child| {
        fold(plan, child, path, read, reports, recorded.as_ref())
    }));
    findings
}

/// Sweeps every slice of `plan` over the file at `path`, each fold
/// resuming behind its parent's recorded text parsed under the file's
/// own name. The file is read once per target the way the CLI reads
/// it, and a target the file fails to read under, or whose syntax
/// check it fails, skips every slice at that target.
fn sweep(plan: &Plan, path: &Path) -> Findings {
    let mut findings = Findings::default();
    let mut read: FxHashMap<Target, Option<Source>> = FxHashMap::default();
    for slice in &plan.slices {
        read.entry(slice.pipeline.target()).or_insert_with(|| {
            let source = slice.pipeline.read_path(path).ok().flatten();
            findings.skipped += usize::from(source.is_none());
            source
        });
    }
    let reports = Reports::default();
    let folded = swept(&plan.roots, |&seat| {
        fold(plan, seat, path, &read, &reports, None)
    });
    assert_eq!(
        folded.folded,
        plan.slices
            .iter()
            .filter(|slice| read[&slice.pipeline.target()].is_some())
            .count(),
        "invariant: every slice at a readable target folds",
    );
    findings.absorb(folded);
    findings
}

/// Formats `path` through the slice's whole fold as one run and panics
/// where the resumed fold's text differs.
fn verify_resumed(slice: &Slice, formatted: &Source, path: &Path) {
    let full = Source::from_path(path)
        .ok()
        .and_then(|source| slice.pipeline.format(source).ok());
    assert_eq!(
        full.as_ref().map(Source::text),
        Some(formatted.text()),
        "resumed fold differs at {} on {}",
        slice.clause(),
        path.display(),
    );
    note_verified();
}

/// Reads the unlanded set off the diagnose pass and panics where it
/// differs from what `settle_report` read off one walk.
fn verify_unlanded(
    pipeline: &Pipeline,
    formatted: &Source,
    editing: &[RuleId],
    unlanded: &[RuleId],
    path: &Path,
) {
    let old_unlanded: Vec<_> = pipeline
        .diagnose(formatted)
        .into_iter()
        .filter(|d| d.severity == Severity::Format && d.fix.is_some())
        .map(|d| d.rule)
        .filter(|rule| !editing.contains(rule))
        .unique()
        .collect();
    assert_eq!(
        old_unlanded,
        unlanded,
        "unlanded set differs on {}",
        path.display()
    );
    note_verified();
}

#[test]
#[cfg_attr(coverage, ignore = "the sweep runs uninstrumented in its own row")]
fn every_width_settles_and_applies_what_it_reports() {
    let files = corpus();
    let previous = panic::take_hook();
    panic::set_hook(Box::new(|info| {
        let at = info
            .location()
            .map_or_else(String::new, |site| format!(" at {site}"));
        let message = info.payload_as_str().unwrap_or("panicked");
        PANIC.with(|cell| cell.replace(Some(format!("the run panicked{at}: {message}"))));
    }));
    let axes = axes();
    let targets = targets_or(TARGETS);
    let widths = widths_or(WIDTHS);
    let plan = Plan::build(&targets, &axes, &widths);
    eprintln!(
        "{} slices, {} resumed behind a parent, at {} widths on {} axes with `target-version` {}",
        plan.slices.len(),
        plan.slices
            .iter()
            .filter(|slice| slice.parent.is_some())
            .count(),
        widths.len(),
        axes.len(),
        target_names(&targets),
    );
    let findings = swept(&files, |path| sweep(&plan, path));
    panic::set_hook(previous);
    report_verified("probes against their reference runs");
    let unread = unread(findings.skipped, files.len(), "sweep");
    let report = format!(
        "{}{}{}{}",
        findings.panicked.render("runs that panicked"),
        findings.rejected.render("runs the pipeline rejected"),
        findings
            .unsettled
            .render("rewrites a second pass would change"),
        findings.unapplied.render("fixes the output never took"),
    );
    assert!(
        report.is_empty(),
        "{} distinct defects across {} files{unread} at {} widths on {} axes with \
         `target-version` {}:{report}",
        findings.total(),
        files.len(),
        widths.len(),
        axes.len(),
        target_names(&targets),
    );
}

#[test]
fn plan_build_resumes_and_lints_each_slice_at_its_own_target() {
    let targets = [None, Some(PythonVersion::PY314)];

    let plan = Plan::build(&targets, &Axis::ALL, &[88, 100]);

    let resumed = plan
        .slices
        .iter()
        .filter_map(|slice| Some((slice, &plan.slices[slice.parent?])))
        .collect_vec();
    assert!(!resumed.is_empty(), "no slice resumed behind a parent");
    assert!(
        resumed
            .iter()
            .all(|(slice, parent)| slice.target == parent.target)
    );
    assert_eq!(
        plan.slices
            .iter()
            .filter(|slice| slice.lint)
            .map(|slice| slice.target)
            .collect_vec(),
        targets,
    );
}

#[test]
fn reports_read_assembles_the_report_its_slices_pipeline_reads() {
    let plan = Plan::build(&[Some(PythonVersion::PY314)], &[Axis::Code], &[88]);
    let [slice] = plan.slices.as_slice() else {
        panic!("one target, axis, and width build one slice");
    };
    let source: Source = "import sys, os\nx=1\nlonger = {'b':1, 'a':2}\n"
        .parse()
        .expect("the case parses");

    let assembled = Reports::default().read(&plan, slice, &source);

    let whole = slice.pipeline.settle_report(&source);
    assert!(whole.editing.len() > 1, "{:?}", whole.editing);
    assert_eq!(assembled.editing, whole.editing);
    assert_eq!(assembled.unlanded, whole.unlanded);
    assert_eq!(assembled.witness, whole.witness);
}

#[test]
fn slice_names_its_target_in_the_clause_and_the_reproduction() {
    let plan = Plan::build(&[Some(PythonVersion::PY314)], &[Axis::Code], &[88]);
    let [slice] = plan.slices.as_slice() else {
        panic!("one target, axis, and width build one slice");
    };

    assert_eq!(slice.clause(), "`target-version` 3.14, code width 88");
    assert_eq!(
        slice.repro(Path::new("a.py")),
        "PROSE_SETTLE_CORPUS=a.py PROSE_SETTLE_AXES=code PROSE_SETTLE_TARGETS=3.14 \
         PROSE_SETTLE_WIDTHS=88 cargo test --test corpus",
    );
}
