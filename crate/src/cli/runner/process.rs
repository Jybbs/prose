//! Per-file processing: read, resolve config, cache-lookup, run the
//! pipeline, and classify the outcome.

use std::{
    cell::RefCell,
    path::Path,
    string::FromUtf8Error,
    sync::atomic::{AtomicBool, Ordering},
};

use ruff_notebook::NotebookIndex;
use ruff_python_ast::PySourceType;
use ruff_source_file::{SourceFile, SourceFileBuilder};

use super::{
    FileOutcome, Pass, RunSetup, has_format_change, notebook, resolve::Resolved, write::Original,
};
use crate::{
    cache::{
        Anchor, CacheEntry, CacheEntryRef, CacheKey, NotebookCells, NotebookCellsRef, RenderedText,
        Rewrite,
    },
    cli::emit::{RefusedEntry, Text},
    cli::exit_status::ExitStatus,
    diagnostics::Diagnostic,
    pipeline::Trips,
    source::{Refusal, Source},
    unstable::UnstableRewrite,
};

thread_local! {
    /// The diagnostics a run over the output of the module this worker's
    /// `run_and_assemble` just settled would report, which `process_rendered`
    /// takes on the same thread to store the output's own entry and, where
    /// that trip landed no edit, its as-written entry.
    static SETTLED: RefCell<Option<Vec<Diagnostic>>> = const { RefCell::new(None) };
}

/// How this run interacts with the on-disk cache.
#[derive(Clone, Copy)]
pub(super) enum CacheMode {
    /// No cache is active for this run (stdin, notebook, or `--no-cache`).
    Disabled,
    /// The cache is active and the own-output ledger does not list the input.
    Active,
    /// The cache is active and the own-output ledger lists the input bytes.
    Marked,
}

impl CacheMode {
    const fn is_active(self) -> bool {
        !matches!(self, Self::Disabled)
    }

    const fn is_marked(self) -> bool {
        matches!(self, Self::Marked)
    }
}

/// One file's outcome beside the text block a `check` rendered for it,
/// `None` where no block was rendered or stored under the run's color.
pub(super) struct Processed {
    pub(super) block: Option<Vec<u8>>,
    pub(super) outcome: FileOutcome,
}

impl From<FileOutcome> for Processed {
    fn from(outcome: FileOutcome) -> Self {
        Self {
            block: None,
            outcome,
        }
    }
}

/// Dispatches `source` by `pass`, collecting the as-written diagnostics
/// on a check pass and building the rewrite through `rewrite` on a
/// format pass. A notebook threads its `index`, a module passes `None`,
/// and `cache` records whether caching is active and whether the
/// own-output ledger lists the input bytes.
pub(super) fn drive(
    source: Source,
    resolved: &Resolved,
    pass: Pass,
    index: Option<NotebookIndex>,
    cache: CacheMode,
    rewrite: impl FnOnce(&Source, &SourceFile) -> Rewrite,
) -> FileOutcome {
    if let Pass::Diagnose { validate } = pass {
        return diagnose_only(source, resolved, validate, index);
    }
    run_and_assemble(source, resolved, pass, index, cache, rewrite)
}

pub(super) fn failed(status: ExitStatus, e: impl std::fmt::Display) -> FileOutcome {
    eprintln!("error: {e}");
    FileOutcome::Failed(status)
}

/// The outcome of a file whose text failed to parse as `name`.
pub(super) fn parse_failure(name: &str, e: impl std::fmt::Display) -> FileOutcome {
    failed(
        ExitStatus::ParseError,
        format_args!("parse error in `{name}`: {e}"),
    )
}

/// The outcome of a file holding syntax its target rejects, printed to
/// stderr naming the file and the position, and carried into the
/// structured outputs. `index` translates a notebook's position into its
/// cell.
pub(super) fn refused(
    source: &Source,
    index: Option<&NotebookIndex>,
    refusal: &Refusal,
    resolved: &Resolved,
) -> FileOutcome {
    let entry = RefusedEntry::new(
        source.source_file(),
        index,
        refusal,
        resolved.pipeline.target(),
    );
    eprintln!("error: {entry}");
    FileOutcome::Refused(Box::new(entry))
}

pub(super) fn process_path(
    path: &Path,
    source_type: PySourceType,
    setup: &RunSetup,
    pass: Pass,
) -> FileOutcome {
    process_rendered(
        path,
        source_type,
        setup,
        pass,
        None,
        &AtomicBool::new(false),
    )
    .outcome
}

/// Processes `path`, rendering its text block through `text` and storing
/// it beside the entry, or reading it back from a hit stored under the
/// same color.
pub(super) fn process_rendered(
    path: &Path,
    source_type: PySourceType,
    setup: &RunSetup,
    pass: Pass,
    text: Option<&Text>,
    stopped: &AtomicBool,
) -> Processed {
    if stopped.load(Ordering::Acquire) {
        return FileOutcome::Failed(ExitStatus::Clean).into();
    }
    let (bytes, original) = match Original::input(path, pass.write_back()) {
        Ok(b) => b,
        Err(e) => return failed(ExitStatus::ConfigError, e).into(),
    };
    let Some(resolved) = setup.resolver.resolve(path, &bytes) else {
        return FileOutcome::Failed(ExitStatus::ConfigError).into();
    };
    let keyed = setup.cache_for(pass).map(|c| {
        (
            c,
            resolved
                .key_prefix
                .key_for(&path.to_string_lossy(), &bytes, source_type),
        )
    });
    // Cache hits and fresh outcomes cross the same commit boundary.
    // The returned key names only bytes that actually reached disk.
    let commit = |outcome: &FileOutcome| -> std::io::Result<Option<CacheKey>> {
        let (
            Some(original),
            FileOutcome::Done {
                rewrite: Rewrite::Changed(kind),
                ..
            },
        ) = (&original, outcome)
        else {
            return Ok(None);
        };
        original.write_atomic(path, kind.written())?;
        Ok(keyed
            .as_ref()
            .filter(|_| !source_type.is_ipynb())
            .map(|(cache, _)| {
                let own = resolved.key_prefix.key_for(
                    &path.to_string_lossy(),
                    kind.written().as_bytes(),
                    source_type,
                );
                cache.record_own_output(&own);
                own
            }))
    };
    let hit = keyed.as_ref().and_then(|(c, k)| c.lookup(k));
    let mut stored = None;
    let bytes = match hit {
        Some(mut entry) => {
            stored = entry.text.take();
            match rehydrate(path, bytes, entry, pass) {
                Ok(outcome) => {
                    if let Err(error) = commit(&outcome) {
                        return failed(ExitStatus::ConfigError, error).into();
                    }
                    let block = text
                        .zip(stored.as_ref())
                        .filter(|(text, stored)| text.color() == stored.color)
                        .and_then(|(_, stored)| stored.block());
                    return Processed { block, outcome };
                }
                // A `check` entry cannot serve a mode needing the rewrite,
                // so the miss branch runs against the bytes it hands back.
                Err(bytes) => bytes,
            }
        }
        None => bytes,
    };
    let source_text = match String::from_utf8(bytes) {
        Ok(t) => t,
        Err(e) => {
            return failed(
                ExitStatus::ConfigError,
                format_args!("{} is not valid UTF-8: {e}", path.display()),
            )
            .into();
        }
    };
    let cache = match &keyed {
        None => CacheMode::Disabled,
        Some((c, k)) if c.owns_output(k) => CacheMode::Marked,
        Some(_) => CacheMode::Active,
    };
    if cache.is_active() {
        SETTLED.take();
    }
    if stopped.load(Ordering::Acquire) {
        return FileOutcome::Failed(ExitStatus::Clean).into();
    }
    let outcome = process_source(
        source_text,
        path.display().to_string(),
        source_type,
        &resolved,
        pass,
        cache,
    );
    let written = match commit(&outcome) {
        Ok(key) => key,
        Err(error) => return failed(ExitStatus::ConfigError, error).into(),
    };
    if stopped.load(Ordering::Acquire) {
        return outcome.into();
    }
    let block = text.and_then(|text| text.render_run(&outcome.run()?).ok());
    if let (
        Some((c, k)),
        FileOutcome::Done {
            diagnostics,
            file,
            notebook_index,
            rewrite,
            unstable,
            ..
        },
    ) = (&keyed, &outcome)
    {
        let insert = |key: &CacheKey, entry: &CacheEntryRef<'_>| {
            if !stopped.load(Ordering::Acquire) {
                c.insert(key, entry);
            }
        };
        if worth_storing(rewrite, pass) {
            let kept = match (&block, text) {
                (Some(block), Some(text)) => Some(RenderedText::new(block, text.color())),
                _ => stored,
            };
            insert(
                k,
                &CacheEntryRef {
                    diagnostics,
                    notebook: source_type.is_ipynb().then(|| NotebookCellsRef {
                        code: file.source_text(),
                        index: notebook_index.as_deref(),
                    }),
                    rewrite,
                    text: kept.as_ref(),
                    unstable: unstable.as_deref(),
                },
            );
        }
        // A settled run stores the diagnostics of its final trip
        // for the next check or format of the landed bytes.
        let settled = SETTLED.take();
        let entry = settled.as_ref().map(|diagnostics| CacheEntryRef {
            diagnostics,
            notebook: None,
            rewrite: &Rewrite::Unchanged,
            text: None,
            unstable: None,
        });
        let landed = match (rewrite, written) {
            (Rewrite::Changed(kind), Some(own)) => {
                if let Some(entry) = &entry {
                    insert(&own, entry);
                }
                Some(kind.written())
            }
            (Rewrite::Unchanged, _) => Some(file.source_text()),
            _ => None,
        };
        // A last trip landing no edit reports against the bytes it read, so
        // its list is the one a `check` of the landed bytes reports. A trip
        // whose edits cancel out reports fixes against the text between its
        // batches, which that `check` never sees.
        if let (Some(landed), Some(entry), Some(prefix)) =
            (landed, &entry, &resolved.as_written_prefix)
            && !has_format_change(entry.diagnostics)
        {
            insert(
                &prefix.key_for(&path.to_string_lossy(), landed.as_bytes(), source_type),
                entry,
            );
        }
    }
    Processed { block, outcome }
}

/// Routes a source text to the notebook or module pipeline path under
/// its diagnostic `name`.
pub(super) fn process_source(
    text: String,
    name: String,
    source_type: PySourceType,
    resolved: &Resolved,
    pass: Pass,
    cache: CacheMode,
) -> FileOutcome {
    if source_type.is_ipynb() {
        return notebook::process(text, name, resolved, pass);
    }
    match Source::read(text, name.as_str(), source_type, resolved.pipeline.target()) {
        Ok(source) => match resolved.pipeline.refusal(&source) {
            Some(refusal) => refused(&source, None, &refusal, resolved),
            None => run_pipeline(source, resolved, pass, cache),
        },
        Err(e) => parse_failure(&name, e),
    }
}

/// Rebuilds the outcome `entry` records against the file's own
/// `bytes`, which an ordinary module hands straight to the
/// `SourceFile`. A notebook reads the cells the entry carries instead,
/// leaving the JSON those bytes hold unparsed.
///
/// # Errors
///
/// Returns the bytes back where the entry cannot serve this mode or
/// where they are not UTF-8.
pub(super) fn rehydrate(
    path: &Path,
    bytes: Vec<u8>,
    entry: CacheEntry,
    pass: Pass,
) -> Result<FileOutcome, Vec<u8>> {
    let (rewrite, unstable) = match (pass, entry.rewrite) {
        // A `check` renders the diagnostics alone, and builds no settle
        // report of its own to render beside them.
        (Pass::Diagnose { .. }, _) => (Rewrite::Skipped, None),
        // Any other mode needs the rewrite, which an entry a `check`
        // wrote under the shared as-written anchor never computed.
        (_, Rewrite::Skipped) => return Err(bytes),
        (_, rewrite) => (rewrite, entry.unstable),
    };
    let (source_text, notebook_index) = match entry.notebook {
        Some(NotebookCells { code, index }) => (code, index),
        None => (
            String::from_utf8(bytes).map_err(FromUtf8Error::into_bytes)?,
            None,
        ),
    };
    let file = SourceFileBuilder::new(path.display().to_string(), source_text).finish();
    Ok(FileOutcome::Done {
        cached: true,
        diagnostics: entry.diagnostics,
        file,
        notebook_index: notebook_index.map(Box::new),
        rewrite,
        unstable,
    })
}

/// Collects the as-written diagnostics, and with `validate` guards the
/// would-be rewrite against an output that fails to re-parse or to
/// compile and against one a trip past the last would change.
fn diagnose_only(
    source: Source,
    resolved: &Resolved,
    validate: bool,
    notebook_index: Option<NotebookIndex>,
) -> FileOutcome {
    let file = source.source_file().clone();
    let (diagnostics, unstable) = if validate {
        match resolved.pipeline.run_as_written(source) {
            Ok((formatted, diagnostics, trips)) => {
                let unstable = trips
                    .capped
                    .then(|| settle_report(resolved, file.source_text(), &formatted))
                    .flatten();
                (diagnostics, unstable)
            }
            Err(e) => return failed(ExitStatus::ConfigError, e),
        }
    } else {
        (resolved.pipeline.diagnose(&source), None)
    };
    FileOutcome::Done {
        cached: false,
        diagnostics,
        file,
        notebook_index: notebook_index.map(Box::new),
        rewrite: Rewrite::Skipped,
        unstable,
    }
}

/// The report a ledger probe hit builds, reading the editing set off
/// the marked input.
fn marked_report(
    resolved: &Resolved,
    original: &str,
    formatted: &Source,
) -> Option<Box<UnstableRewrite>> {
    UnstableRewrite::detect_marked(&resolved.pipeline, &resolved.config, original, formatted)
        .map(Box::new)
}

/// The settle report a `format` run makes over `formatted`, its output
/// for `original`, re-applying only the rules that edited on one of
/// the run's `trips`.
fn narrowed_report(
    resolved: &Resolved,
    original: &str,
    formatted: &Source,
    trips: &Trips,
) -> Option<Box<UnstableRewrite>> {
    UnstableRewrite::detect_narrowed(
        &resolved.pipeline,
        &resolved.config,
        original,
        formatted,
        trips,
    )
    .map(Box::new)
}

/// Runs the pipeline and assembles the outcome, deferring the rewrite
/// to `rewrite`. The caller handles the diagnose-only pass, while an
/// `AsWritten` anchor takes the rewrite beside the as-written
/// diagnostics an output format renders with it. A rewritten notebook
/// re-parses the JSON it will write, failing where a cell boundary was
/// lost.
fn run_and_assemble(
    source: Source,
    resolved: &Resolved,
    pass: Pass,
    notebook_index: Option<NotebookIndex>,
    cache: CacheMode,
    rewrite: impl FnOnce(&Source, &SourceFile) -> Rewrite,
) -> FileOutcome {
    let file = source.source_file().clone();
    let run = match pass.anchor() {
        Anchor::AsWritten => resolved.pipeline.run_as_written(source),
        Anchor::Rewritten => resolved.pipeline.run(source),
    };
    match run {
        Ok((formatted, diagnostics, trips)) => {
            let rewrite = rewrite(&formatted, &file);
            if let Rewrite::Changed(kind) = &rewrite
                && formatted.is_notebook()
                && notebook::as_written(kind.written(), file.name()).is_none()
            {
                return failed(
                    ExitStatus::ConfigError,
                    format_args!("{} did not re-read as a notebook", file.name()),
                );
            }
            let unstable = resolved
                .config
                .report_unstable_output
                .then(|| narrowed_report(resolved, file.source_text(), &formatted, &trips))
                .flatten()
                .and_then(|report| {
                    if cache.is_marked() && pass.write_back() {
                        marked_report(resolved, file.source_text(), &formatted)
                    } else {
                        Some(report)
                    }
                });
            // A last trip that left the text as it read it proves a run over
            // the output edits nothing and reports that trip's diagnostics
            // and the settled lints. The compile gate checks semantic errors
            // alone, so an output holding syntax the target rejects is left
            // to the next run, which refuses it. Skip both when caching is
            // disabled because no entry will be written for the output.
            if cache.is_active()
                && matches!(pass, Pass::Rewrite)
                && !trips.capped
                && unstable.is_none()
                && !formatted.is_notebook()
                && matches!(rewrite, Rewrite::Changed(_) | Rewrite::Unchanged)
                && formatted.refusals(resolved.pipeline.target()).is_empty()
            {
                SETTLED.set(Some(diagnostics[trips.last_trip_at..].to_vec()));
            }
            FileOutcome::Done {
                cached: false,
                diagnostics,
                file,
                notebook_index: notebook_index.map(Box::new),
                rewrite,
                unstable,
            }
        }
        Err(e) => failed(ExitStatus::ConfigError, e),
    }
}

/// Runs a text source through the pipeline via [`drive`], building the
/// text rewrite from the formatted output against the original. A module
/// carries no notebook index.
fn run_pipeline(source: Source, resolved: &Resolved, pass: Pass, cache: CacheMode) -> FileOutcome {
    drive(source, resolved, pass, None, cache, |formatted, file| {
        formatted
            .changed_from(file.source_text())
            .map_or(Rewrite::Unchanged, |text| Rewrite::text(text.to_owned()))
    })
}

/// The settle report `check --validate` makes over `formatted`, the
/// run's output for `original`, re-applying every enabled rule.
fn settle_report(
    resolved: &Resolved,
    original: &str,
    formatted: &Source,
) -> Option<Box<UnstableRewrite>> {
    UnstableRewrite::detect(&resolved.pipeline, &resolved.config, original, formatted).map(Box::new)
}

/// True where an entry recording `rewrite` is worth writing. A
/// `Changed` rewrite under a write-back pass is skipped, because the
/// commit replaces the bytes its key was drawn from. Every other
/// pairing stores.
fn worth_storing(rewrite: &Rewrite, pass: Pass) -> bool {
    !(pass.write_back() && matches!(rewrite, Rewrite::Changed(_)))
}

#[cfg(test)]
mod tests {
    use std::{assert_matches, path::PathBuf};

    use rstest::rstest;
    use ruff_diagnostics::Edit;
    use ruff_python_ast::PythonVersion;
    use tempfile::TempDir;

    use super::super::{report::status_from_outcomes, resolve::ConfigResolver};
    use super::*;
    use crate::{
        cache::{Cache, RewriteKind},
        config::Config,
        pipeline::{Pipeline, Sharing},
        rules::{RuleId, align_equals::AlignEquals},
        testing::{
            GroupSentinelRule, breaks_parse, never_settles, notebook_index, parse, prefix_rule,
            range, stepping, toggling,
        },
    };

    #[test]
    fn a_marked_output_the_next_run_rewrites_proves_the_defect() {
        let pipeline = || {
            Pipeline::from_rules(vec![
                Box::new(AlignEquals::from_config(&Config::default())),
                Box::new(never_settles("widener")),
            ])
            .sharing(Sharing::Never)
        };
        let [first, second] = landed_twice(
            || Resolved::over(pipeline()),
            "x = 1\nzz = 2\n",
            Pass::Rewrite,
        );

        assert_matches!(
            &first,
            FileOutcome::Done {
                rewrite: Rewrite::Changed(kind),
                unstable: Some(report),
                ..
            } if kind.written() == "yyyyyyyyy = 1\nzz       = 2\n"
                && report.first == kind.written()
                && report.rules == [AlignEquals::SLUG, RuleId::from("widener")],
            "the unmarked run falls back to the full selection and marks its output on close",
        );
        assert_matches!(
            &second,
            FileOutcome::Done {
                unstable: Some(report),
                ..
            } if report.rules == [AlignEquals::SLUG]
                && report.first == "yyyyyyyyyyyyyyyyy = 1\nzz               = 2\n",
            "the marked run narrows through `marked_report` to the rule editing the marked bytes",
        );
    }

    /// A pipeline whose rule edits on every trip, so no run settles.
    fn endless() -> Pipeline {
        Pipeline::from_rules(vec![Box::new(never_settles("widener"))])
    }

    /// Writes `seed`, runs `pass` over it twice, the landed bytes between
    /// the runs, and returns each run's outcome.
    fn landed_twice(resolved: impl Fn() -> Resolved, seed: &str, pass: Pass) -> [FileOutcome; 2] {
        landed(|_| resolved(), seed, [pass; 2])
    }

    /// Writes `seed`, runs the first of `passes` over it and then the
    /// second over the bytes the first landed, each under the resolution
    /// `resolved` builds for it, and returns each run's outcome. Each run
    /// opens the cache afresh, as the CLI does, so the second reads the
    /// ledger the first appended to.
    fn landed(
        resolved: impl Fn(Pass) -> Resolved,
        seed: &str,
        [first, then]: [Pass; 2],
    ) -> [FileOutcome; 2] {
        let tmp = TempDir::new().expect("tempdir");
        let path = tmp.path().join("a.py");
        fs_err::write(&path, seed).expect("writes the seed");
        let run = |pass| {
            let resolver = ConfigResolver::over(resolved(pass));
            let setup = RunSetup {
                cache: Some(Cache::in_store(tmp.path().join("cache"))),
                cwd: resolver.seed(&Config::default()),
                resolver,
                verbose: false,
            };
            let outcome = process_path(&path, PySourceType::Python, &setup, pass);
            setup.close_cache(pass);
            outcome
        };
        let first = run(first);
        [first, run(then)]
    }

    #[test]
    fn a_settled_rewrite_stores_the_entry_its_output_reads() {
        let [first, second] =
            landed_twice(|| Resolved::over(stepping(2)), "a = 1\n", Pass::Rewrite);

        assert_matches!(
            &first,
            FileOutcome::Done {
                rewrite: Rewrite::Changed(_),
                ..
            }
        );
        assert_matches!(
            &second,
            FileOutcome::Done {
                cached: true,
                diagnostics,
                rewrite: Rewrite::Unchanged,
                ..
            } if diagnostics.is_empty(),
            "the run over the landed bytes reads the entry the first stored",
        );
    }

    #[rstest]
    #[case::rewritten("a = 1\n")]
    #[case::unchanged("c = 1\n")]
    fn a_check_after_a_settled_format_reads_its_entry(#[case] seed: &str) {
        let [_, check] = landed(
            |pass| Resolved::anchored(stepping(2), pass.anchor()),
            seed,
            [Pass::Rewrite, CHECK],
        );

        assert_matches!(
            &check,
            FileOutcome::Done {
                cached: true,
                diagnostics,
                ..
            } if diagnostics.is_empty(),
        );
    }

    #[test]
    fn a_check_after_a_format_whose_last_trip_cancels_out_reads_no_entry() {
        // Registered slugs, since the cache stores each format fix's
        // message by its rule's slug.
        let cancelling = || {
            Pipeline::from_rules(vec![
                Box::new(prefix_rule("align-colons", "x", "y")),
                Box::new(prefix_rule("align-equals", "y", "x")),
            ])
            .sharing(Sharing::Never)
        };

        let [format, check] = landed(
            |pass| Resolved::anchored(cancelling(), pass.anchor()),
            "x = 1\n",
            [Pass::Rewrite, CHECK],
        );

        assert_matches!(
            &format,
            FileOutcome::Done {
                rewrite: Rewrite::Unchanged,
                ..
            }
        );
        assert_matches!(&check, FileOutcome::Done { cached: false, .. });
    }

    /// Runs `pass` over the file at `path` against the cache under `store`,
    /// opening it afresh as the CLI does.
    fn processed(store: &Path, path: &Path, pass: Pass, text: Option<&Text>) -> Processed {
        let pipeline =
            Pipeline::for_rule("align-equals", &Config::default()).expect("rule is registered");
        let resolver = ConfigResolver::over(Resolved::over(pipeline));
        let setup = RunSetup {
            cache: Some(Cache::in_store(store.to_path_buf())),
            cwd: resolver.seed(&Config::default()),
            resolver,
            verbose: false,
        };
        process_rendered(
            path,
            PySourceType::Python,
            &setup,
            pass,
            text,
            &AtomicBool::new(false),
        )
    }

    const CHECK: Pass = Pass::Diagnose { validate: false };

    /// A folder holding `a.py` over `source`, which `align-equals` reports.
    fn seeded(source: &str) -> (TempDir, PathBuf) {
        let tmp = TempDir::new().expect("tempdir");
        let path = tmp.path().join("a.py");
        fs_err::write(&path, source).expect("writes the seed");
        (tmp, path)
    }

    const MISALIGNED: &str = "x = 1\nyy = 2\n";

    #[test]
    fn a_cancelled_worker_does_not_format_or_insert() {
        let (tmp, path) = seeded(MISALIGNED);
        let setup = RunSetup {
            cache: Some(Cache::in_store(tmp.path().join("cache"))),
            ..RunSetup::new(
                &super::super::RuleFilter::default(),
                true,
                CHECK.anchor(),
                false,
            )
            .expect("setup")
        };
        let stopped = AtomicBool::new(true);
        let processed = process_rendered(
            &path,
            PySourceType::Python,
            &setup,
            CHECK,
            Some(&Text::new(false)),
            &stopped,
        );
        assert!(processed.block.is_none());
        assert_matches!(processed.outcome, FileOutcome::Failed(ExitStatus::Clean));
        assert!(!setup.cache.expect("cache").inserted());
    }

    #[test]
    fn a_stored_block_serves_a_hit_under_the_same_color() {
        let (tmp, path) = seeded(MISALIGNED);
        let text = Text::new(false);

        let first = processed(tmp.path(), &path, CHECK, Some(&text));
        let second = processed(tmp.path(), &path, CHECK, Some(&text));

        assert!(first.block.as_ref().is_some_and(|block| !block.is_empty()));
        assert_matches!(&second.outcome, FileOutcome::Done { cached: true, .. });
        assert_eq!(second.block, first.block, "the hit writes the stored bytes");
    }

    #[test]
    fn a_hit_under_the_other_color_renders_again() {
        let (tmp, path) = seeded(MISALIGNED);

        processed(tmp.path(), &path, CHECK, Some(&Text::new(false)));
        let second = processed(tmp.path(), &path, CHECK, Some(&Text::new(true)));

        assert_matches!(&second.outcome, FileOutcome::Done { cached: true, .. });
        assert_eq!(second.block, None);
    }

    #[test]
    fn an_edited_source_misses_and_stores_its_own_block() {
        let (tmp, path) = seeded(MISALIGNED);
        let text = Text::new(false);
        let first = processed(tmp.path(), &path, CHECK, Some(&text));
        fs_err::write(&path, "a = 1\nbbb = 2\n").expect("edits the source");

        let second = processed(tmp.path(), &path, CHECK, Some(&text));

        assert_matches!(&second.outcome, FileOutcome::Done { cached: false, .. });
        assert_ne!(second.block, first.block);
    }

    #[test]
    fn a_structured_format_keeps_the_stored_block() {
        let (tmp, path) = seeded("x = 1\n");
        let text = Text::new(false);
        let first = processed(tmp.path(), &path, CHECK, Some(&text));

        processed(tmp.path(), &path, Pass::Both, None);
        let third = processed(tmp.path(), &path, CHECK, Some(&text));

        assert!(first.block.is_some());
        assert_matches!(&third.outcome, FileOutcome::Done { cached: true, .. });
        assert_eq!(third.block, first.block);
    }

    #[test]
    fn a_colored_block_serves_only_a_colored_hit() {
        let (tmp, path) = seeded(MISALIGNED);
        let first = processed(tmp.path(), &path, CHECK, Some(&Text::new(true)));

        let plain = processed(tmp.path(), &path, CHECK, Some(&Text::new(false)));
        let painted = processed(tmp.path(), &path, CHECK, Some(&Text::new(true)));

        assert!(first.block.is_some());
        assert_eq!(plain.block, None);
        assert_eq!(painted.block, first.block);
    }

    #[test]
    fn a_landed_rewrite_carries_no_block_from_its_source() {
        let (tmp, path) = seeded(MISALIGNED);
        let text = Text::new(false);
        let first = processed(tmp.path(), &path, CHECK, Some(&text));
        let landed = processed(tmp.path(), &path, Pass::Rewrite, None);
        let FileOutcome::Done {
            rewrite: Rewrite::Changed(kind),
            ..
        } = &landed.outcome
        else {
            panic!("the misaligned source is rewritten");
        };
        fs_err::write(&path, kind.written()).expect("lands the rewrite");

        let again = processed(tmp.path(), &path, CHECK, Some(&text));

        assert!(first.block.is_some());
        assert_eq!(again.block, None);
    }

    #[test]
    fn a_capped_rewrite_stores_no_entry_for_its_output() {
        let [_, second] = landed_twice(|| Resolved::over(endless()), "a = 1\n", Pass::Rewrite);

        assert_matches!(&second, FileOutcome::Done { cached: false, .. });
    }

    #[test]
    fn a_capped_rewrite_unreported_stores_no_entry_for_its_output() {
        let unreported = || {
            let mut resolved = Resolved::over(endless());
            resolved.config.report_unstable_output = false;
            resolved
        };

        let [_, second] = landed_twice(unreported, "a = 1\n", Pass::Rewrite);

        assert_matches!(&second, FileOutcome::Done { cached: false, .. });
    }

    #[test]
    fn a_structured_rewrite_stores_no_entry_for_its_output() {
        let [_, second] = landed_twice(|| Resolved::over(stepping(2)), "a = 1\n", Pass::Both);

        assert_matches!(&second, FileOutcome::Done { cached: false, .. });
    }

    #[test]
    fn a_rewrite_into_syntax_the_target_rejects_is_refused_on_the_next_run() {
        let unary = || {
            Resolved::over(
                Pipeline::from_rules(vec![Box::new(prefix_rule(
                    "a-to-match",
                    "a",
                    "match 1:\n    case +1:\n        pass",
                ))])
                .targeting(Some(PythonVersion::PY314)),
            )
        };

        let [_, second] = landed_twice(unary, "a\n", Pass::Rewrite);

        assert_matches!(&second, FileOutcome::Refused(_));
    }

    #[rstest]
    fn a_rewrite_settling_within_eight_trips_carries_no_report(
        #[values(Pass::Both, Pass::Preview, Pass::Rewrite, Pass::Diagnose { validate: true })]
        pass: Pass,
        #[values(CacheMode::Disabled, CacheMode::Marked)] cache: CacheMode,
    ) {
        let endless = Pipeline::from_rules(vec![Box::new(never_settles("widener"))]);
        let outcomes = [stepping(2), stepping(8), endless].map(|pipeline| {
            let resolved = Resolved::over(pipeline);
            run_pipeline(parse("a = 1\n"), &resolved, pass, cache)
        });

        assert_matches!(
            &outcomes,
            [
                FileOutcome::Done { unstable: None, .. },
                FileOutcome::Done { unstable: None, .. },
                FileOutcome::Done {
                    unstable: Some(_),
                    ..
                },
            ],
            "only the rewrite a ninth trip would change carries a report",
        );
    }

    #[rstest]
    fn a_rewrite_landing_back_on_its_input_carries_a_report(
        #[values(Pass::Both, Pass::Preview, Pass::Rewrite, Pass::Diagnose { validate: true })]
        pass: Pass,
    ) {
        let resolved = Resolved::over(toggling());

        let outcome = run_pipeline(parse("x = 1\n"), &resolved, pass, CacheMode::Disabled);

        assert_matches!(
            &outcome,
            FileOutcome::Done {
                unstable: Some(_),
                ..
            }
        );
    }

    #[test]
    fn a_settled_rewrite_carries_no_report() {
        let resolved = Resolved::over(Pipeline::with_defaults(&Config::default()));

        let outcome = run_pipeline(
            parse("alpha = 1\nb = 22\n"),
            &resolved,
            Pass::Rewrite,
            CacheMode::Disabled,
        );

        assert_matches!(
            &outcome,
            FileOutcome::Done {
                rewrite: Rewrite::Changed(_),
                unstable: None,
                ..
            }
        );
    }

    #[test]
    fn check_validate_fails_on_unparseable_rule_output() {
        let resolved = Resolved::over(Pipeline::from_rules(vec![Box::new(breaks_parse())]));
        let source = parse("x = 1\n");

        let outcome = run_pipeline(
            source,
            &resolved,
            Pass::Diagnose { validate: true },
            CacheMode::Disabled,
        );

        assert_matches!(outcome, FileOutcome::Failed(ExitStatus::ConfigError));
    }

    #[test]
    fn check_without_validate_builds_no_settle_report() {
        let resolved = Resolved::over(Pipeline::from_rules(vec![Box::new(never_settles(
            "widener",
        ))]));

        let outcome = run_pipeline(
            parse("x = 1\n"),
            &resolved,
            Pass::Diagnose { validate: false },
            CacheMode::Disabled,
        );

        assert_matches!(outcome, FileOutcome::Done { unstable: None, .. });
    }

    #[test]
    fn check_without_validate_ignores_unparseable_rule_output() {
        let resolved = Resolved::over(Pipeline::from_rules(vec![Box::new(breaks_parse())]));
        let source = parse("x = 1\n");

        let outcome = run_pipeline(
            source,
            &resolved,
            Pass::Diagnose { validate: false },
            CacheMode::Disabled,
        );

        assert_matches!(
            outcome,
            FileOutcome::Done {
                rewrite: Rewrite::Skipped,
                ..
            }
        );
    }

    #[rstest]
    fn every_pass_lands_a_rewrite_a_rule_still_edits(
        #[values(Pass::Both, Pass::Preview, Pass::Rewrite, Pass::Diagnose { validate: true })]
        pass: Pass,
    ) {
        let resolved = Resolved::over(Pipeline::from_rules(vec![Box::new(never_settles(
            "widener",
        ))]));
        let source = parse("x = 1\n");

        let outcome = run_pipeline(source, &resolved, pass, CacheMode::Disabled);

        assert_matches!(
            &outcome,
            FileOutcome::Done {
                unstable: Some(report),
                ..
            } if report.rules == [RuleId::from("widener")]
                && report.first == "yyyyyyyyy = 1\n"
                && report.second == "yyyyyyyyyy = 1\n"
        );
    }

    #[rstest]
    fn no_format_pass_reports_a_rewrite_the_config_holds_quiet(
        #[values(Pass::Both, Pass::Rewrite)] pass: Pass,
    ) {
        let mut resolved = Resolved::over(Pipeline::from_rules(vec![Box::new(never_settles(
            "widener",
        ))]));
        resolved.config.report_unstable_output = false;

        let outcome = run_pipeline(parse("x = 1\n"), &resolved, pass, CacheMode::Disabled);

        assert_matches!(outcome, FileOutcome::Done { unstable: None, .. });
    }

    #[test]
    fn process_path_returns_config_error_on_missing_file() {
        let tmp = TempDir::new().expect("tempdir");
        let resolver = ConfigResolver::new(Vec::new(), Vec::new(), Anchor::AsWritten);
        let cwd = resolver.seed(&Config::default());
        let setup = RunSetup {
            cache: None,
            cwd,
            resolver,
            verbose: false,
        };
        let outcome = process_path(
            &tmp.path().join("does_not_exist.py"),
            PySourceType::Python,
            &setup,
            Pass::Diagnose { validate: false },
        );
        assert_matches!(outcome, FileOutcome::Failed(ExitStatus::ConfigError));
    }

    #[rstest]
    #[case::structured_format(Pass::Both, true)]
    #[case::check(Pass::Diagnose { validate: false }, false)]
    #[case::preview(Pass::Preview, true)]
    #[case::rewrite(Pass::Rewrite, true)]
    fn rehydrate_carries_the_settle_report_only_into_a_rewriting_pass(
        #[case] pass: Pass,
        #[case] carried: bool,
    ) {
        let entry = CacheEntry {
            diagnostics: Vec::new(),
            notebook: None,
            rewrite: Rewrite::text("yy = 1\n".to_owned()),
            text: None,
            unstable: Some(Box::new(UnstableRewrite::sample("widener"))),
        };

        let outcome = rehydrate(Path::new("a.py"), b"x = 1\n".to_vec(), entry, pass);

        assert_matches!(
            outcome,
            Ok(FileOutcome::Done { unstable, .. }) if unstable.is_some() == carried
        );
    }

    #[test]
    fn rehydrate_hands_the_bytes_back_for_a_skipped_entry() {
        let entry = CacheEntry {
            diagnostics: Vec::new(),
            notebook: None,
            rewrite: Rewrite::Skipped,
            text: None,
            unstable: None,
        };
        assert_matches!(
            rehydrate(Path::new("a.py"), b"x = 1\n".to_vec(), entry, Pass::Both),
            Err(bytes) if bytes == b"x = 1\n"
        );
    }

    #[test]
    fn rehydrate_marks_a_check_mode_outcome_skipped() {
        let entry = CacheEntry {
            diagnostics: Vec::new(),
            notebook: None,
            rewrite: Rewrite::text("y = 1\n".to_owned()),
            text: None,
            unstable: None,
        };
        let outcome = rehydrate(
            Path::new("a.py"),
            b"x = 1\n".to_vec(),
            entry,
            Pass::Diagnose { validate: false },
        );
        assert_matches!(
            outcome,
            Ok(FileOutcome::Done {
                rewrite: Rewrite::Skipped,
                ..
            })
        );
    }

    #[test]
    fn rehydrate_reads_a_notebook_entry_off_its_stored_cells() {
        let entry = CacheEntry {
            diagnostics: Vec::new(),
            notebook: Some(NotebookCells {
                code: "x = 1\n".to_owned(),
                index: Some(notebook_index(&["x = 1\n"])),
            }),
            rewrite: Rewrite::Skipped,
            text: None,
            unstable: None,
        };

        // The bytes are no notebook at all, so an outcome carrying the
        // cells proves the hit never read them back as JSON.
        let outcome = rehydrate(
            Path::new("nb.ipynb"),
            b"not a notebook".to_vec(),
            entry,
            Pass::Diagnose { validate: false },
        );

        assert_matches!(
            outcome,
            Ok(FileOutcome::Done { file, notebook_index: Some(index), .. })
                if file.source_text() == "x = 1\n" && *index == notebook_index(&["x = 1\n"])
        );
    }

    #[test]
    fn rehydrate_serves_a_changed_rewrite_to_a_format_mode() {
        let entry = CacheEntry {
            diagnostics: Vec::new(),
            notebook: None,
            rewrite: Rewrite::text("y = 1\n".to_owned()),
            text: None,
            unstable: None,
        };
        let outcome = rehydrate(Path::new("a.py"), b"x = 1\n".to_vec(), entry, Pass::Both);
        assert_matches!(
            outcome,
            Ok(FileOutcome::Done { rewrite: Rewrite::Changed(RewriteKind::Text(text)), .. })
                if text == "y = 1\n"
        );
    }

    #[test]
    fn rehydrate_serves_a_passed_over_rewrite_to_a_text_format() {
        let entry = CacheEntry {
            diagnostics: Vec::new(),
            notebook: None,
            rewrite: Rewrite::PassedOver,
            text: None,
            unstable: None,
        };
        let outcome = rehydrate(Path::new("a.py"), b"x = 1\n".to_vec(), entry, Pass::Rewrite);
        assert_matches!(
            outcome,
            Ok(FileOutcome::Done {
                rewrite: Rewrite::PassedOver,
                ..
            })
        );
    }

    #[test]
    fn rehydrate_serves_an_unchanged_rewrite_as_no_edit() {
        let entry = CacheEntry {
            diagnostics: Vec::new(),
            notebook: None,
            rewrite: Rewrite::Unchanged,
            text: None,
            unstable: None,
        };
        let outcome = rehydrate(Path::new("a.py"), b"x = 1\n".to_vec(), entry, Pass::Both);
        assert_matches!(
            outcome,
            Ok(FileOutcome::Done {
                rewrite: Rewrite::Unchanged,
                ..
            })
        );
    }

    #[test]
    fn rewrite_pass_fails_on_unparseable_rule_output() {
        let resolved = Resolved::over(Pipeline::from_rules(vec![Box::new(breaks_parse())]));
        let source = parse("x = 1\n");

        let outcome = run_pipeline(source, &resolved, Pass::Rewrite, CacheMode::Disabled);

        assert_matches!(outcome, FileOutcome::Failed(ExitStatus::ConfigError));
    }

    #[test]
    fn run_pipeline_reports_unchanged_when_edits_cancel() {
        let range = range(0, 1);
        // `x-to-y` still edits the cancelled output, so a settle check
        // ahead of the `Rewrite::Changed` guard would fail this file.
        let resolved = Resolved::over(Pipeline::from_rules(vec![
            Box::new(GroupSentinelRule {
                groups: vec![vec![Edit::range_replacement("y".to_owned(), range)]],
                id: RuleId::from("x-to-y"),
            }),
            Box::new(GroupSentinelRule {
                groups: vec![vec![Edit::range_replacement("x".to_owned(), range)]],
                id: RuleId::from("y-to-x"),
            }),
        ]));
        let source = parse("x = 1\n");

        let outcome = run_pipeline(source, &resolved, Pass::Rewrite, CacheMode::Disabled);

        assert_matches!(
            &outcome,
            FileOutcome::Done {
                diagnostics,
                rewrite: Rewrite::Unchanged,
                ..
            } if diagnostics.len() == 2
        );
        assert_eq!(
            status_from_outcomes(std::slice::from_ref(&outcome), false),
            ExitStatus::Clean,
        );
    }

    #[test]
    fn uncached_rewrite_skips_settled_diagnostics() {
        let resolved = Resolved::over(
            Pipeline::with_defaults(&Config::default()).targeting(Some(PythonVersion::PY314)),
        );

        SETTLED.take();
        let uncached = run_pipeline(
            parse("alpha = 1\nb = 22\n"),
            &resolved,
            Pass::Rewrite,
            CacheMode::Disabled,
        );
        assert_matches!(
            uncached,
            FileOutcome::Done {
                rewrite: Rewrite::Changed(_),
                ..
            }
        );
        assert!(
            SETTLED.take().is_none(),
            "disabled cache mode must not compute settled output diagnostics",
        );

        let cached = run_pipeline(
            parse("alpha = 1\nb = 22\n"),
            &resolved,
            Pass::Rewrite,
            CacheMode::Active,
        );
        assert_matches!(
            cached,
            FileOutcome::Done {
                rewrite: Rewrite::Changed(_),
                ..
            }
        );
        assert!(
            SETTLED.take().is_some(),
            "active cache mode populates settled output diagnostics",
        );
    }

    #[test]
    fn validate_reports_a_rewrite_despite_the_config_key() {
        let mut resolved = Resolved::over(Pipeline::from_rules(vec![Box::new(never_settles(
            "widener",
        ))]));
        resolved.config.report_unstable_output = false;

        let outcome = run_pipeline(
            parse("x = 1\n"),
            &resolved,
            Pass::Diagnose { validate: true },
            CacheMode::Disabled,
        );

        assert_matches!(
            outcome,
            FileOutcome::Done {
                unstable: Some(_),
                ..
            }
        );
    }

    #[rstest]
    #[case::changed_under_a_commit(Rewrite::text("y = 1\n".to_owned()), Pass::Rewrite, false)]
    #[case::changed_under_a_structured_commit(Rewrite::text("y = 1\n".to_owned()), Pass::Both, false)]
    #[case::changed_under_a_preview(Rewrite::text("y = 1\n".to_owned()), Pass::Preview, true)]
    #[case::unchanged_under_a_commit(Rewrite::Unchanged, Pass::Rewrite, true)]
    #[case::passed_over_under_a_commit(Rewrite::PassedOver, Pass::Rewrite, true)]
    #[case::skipped_under_a_check(Rewrite::Skipped, Pass::Diagnose { validate: false }, true)]
    fn worth_storing_drops_only_a_rewrite_a_committing_pass_lands(
        #[case] rewrite: Rewrite,
        #[case] pass: Pass,
        #[case] stores: bool,
    ) {
        assert_eq!(worth_storing(&rewrite, pass), stores);
    }
}
