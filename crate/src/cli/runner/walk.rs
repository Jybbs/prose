//! The parallel walk over the input paths, each file started as the walk
//! yields it, its outcomes returned in walker order and its rendered
//! blocks drained to the stream in that order as each lands.

use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    },
};

use rayon::iter::{IndexedParallelIterator, IntoParallelIterator, ParallelIterator};
use ruff_python_ast::PySourceType;

use super::{FileOutcome, Pass, process::failed};
use crate::{
    cli::exit_status::ExitStatus,
    walker::{self, Found, SizedEntry},
};

/// One walk entry's outcome paired with the block its own worker
/// rendered, `None` for an entry that yields neither.
type Landed = anyhow::Result<Option<(FileOutcome, Vec<u8>)>>;

/// Pairs each collected entry with its output slot and orders the
/// schedule largest-first so large files start immediately on the rayon
/// pool rather than trailing at the end of a run.
fn schedule_largest_first(entries: Vec<SizedEntry>) -> Vec<(usize, SizedEntry)> {
    let mut scheduled: Vec<(usize, SizedEntry)> = entries.into_iter().enumerate().collect();
    scheduled.sort_by(|a, b| b.1.size.cmp(&a.1.size).then_with(|| a.0.cmp(&b.0)));
    scheduled
}

/// Runs `handle` over each formattable file the walk of `paths` yields,
/// on the rayon pool, returning the outcomes in walker order.
/// Formattable files are scheduled largest-first so a large file
/// discovered late in the walk does not leave other cores idle at the
/// tail, with no channel or reorder-map overhead. A single-entry walk
/// runs directly on the calling thread so rule-level parallelism stays
/// active. A rejected path fails with an error naming the subcommand of
/// `pass`.
pub(super) fn process_paths<F>(paths: &[PathBuf], pass: Pass, handle: F) -> Vec<FileOutcome>
where
    F: Fn(&Path, PySourceType) -> FileOutcome + Send + Sync,
{
    let entries = walker::walk_sized(paths);
    if entries.len() <= 1 {
        return entries
            .iter()
            .filter_map(|entry| outcome_of(&handle, &entry.found, pass))
            .collect();
    }
    let scheduled = schedule_largest_first(entries);
    let next = AtomicUsize::new(0);
    let mut landed: Vec<(usize, Option<FileOutcome>)> = (0..scheduled.len())
        .into_par_iter()
        .with_max_len(1)
        .map(|_| {
            let (slot, entry) = &scheduled[next.fetch_add(1, Ordering::Relaxed)];
            (*slot, outcome_of(&handle, &entry.found, pass))
        })
        .collect();
    landed.sort_unstable_by_key(|(slot, _)| *slot);
    landed.into_iter().filter_map(|(_, out)| out).collect()
}

/// The files [`stream_paths`] schedules ahead of its writer, a bound on
/// the pending blocks that leaves the pool work while a slow file holds
/// the head of the queue.
fn window() -> usize {
    rayon::current_num_threads() * 32
}

/// Runs `handle` over the walk on the rayon pool, starting each file as
/// the walk yields it within [`window`], and hands each file's rendered
/// block to `write` in walker order, releasing a block as soon as every
/// entry ahead of it has landed. Rendering happens in the worker that
/// produced the outcome. A single-entry walk runs directly on the calling
/// thread so rule-level parallelism stays active. Returns the outcomes in
/// walker order, the same order [`process_paths`] returns.
pub(super) fn stream_paths<F, W>(
    paths: &[PathBuf],
    pass: Pass,
    handle: F,
    mut write: W,
) -> anyhow::Result<Vec<FileOutcome>>
where
    F: Fn(&Path, PySourceType, &AtomicBool) -> anyhow::Result<(FileOutcome, Vec<u8>)> + Send + Sync,
    W: FnMut(&[u8]) -> anyhow::Result<()>,
{
    let mut walk = walker::walk(paths).peekable();
    let Some(first) = walk.next() else {
        return Ok(Vec::new());
    };
    let stopped = AtomicBool::new(false);
    let mut outcomes = Vec::new();
    let mut emit = |result: Landed| -> anyhow::Result<()> {
        if let Some((outcome, block)) = result? {
            write(&block)?;
            outcomes.push(outcome);
        }
        Ok(())
    };
    let serial = walk.peek().is_none() || rayon::current_thread_index().is_some();
    let mut entries = std::iter::once(first).chain(walk);
    if serial {
        for entry in entries {
            emit(landed(&handle, &entry, pass, &stopped))?;
        }
        return Ok(outcomes);
    }

    // One slot per scheduled file, released only by the ordered writer.
    // No pool thread waits for another worker to make room in a queue.
    let handle = &handle;
    let stopped = &stopped;
    rayon::in_place_scope_fifo(|scope| -> anyhow::Result<()> {
        let window = window();
        let mut pending = VecDeque::with_capacity(window);
        loop {
            while pending.len() < window && !stopped.load(Ordering::Acquire) {
                let Some(entry) = entries.next() else { break };
                let (sender, receiver) = mpsc::sync_channel(1);
                pending.push_back(receiver);
                scope.spawn_fifo(move |_| {
                    if !stopped.load(Ordering::Acquire)
                        && sender.send(landed(handle, &entry, pass, stopped)).is_err()
                    {
                        stopped.store(true, Ordering::Release);
                    }
                });
            }
            let Some(next) = pending.pop_front() else {
                break;
            };
            if let Err(error) = next.recv().map_err(anyhow::Error::from).and_then(&mut emit) {
                stopped.store(true, Ordering::Release);
                return Err(error);
            }
        }
        Ok(())
    })?;
    Ok(outcomes)
}

/// Runs `handle` over the file one walk entry names. A rejected path or
/// a walk error lands as a failure beside an empty block without reaching
/// `handle`, and a passed-over symlink lands `None` after a note on
/// stderr.
fn landed<F>(
    handle: &F,
    entry: &Result<Found, ignore::Error>,
    pass: Pass,
    stopped: &AtomicBool,
) -> Landed
where
    F: Fn(&Path, PySourceType, &AtomicBool) -> anyhow::Result<(FileOutcome, Vec<u8>)>,
{
    let failed = |outcome| Ok(Some((outcome, Vec::new())));
    match entry {
        Ok(Found::Formattable(path, source_type)) => handle(path, *source_type, stopped).map(Some),
        Ok(Found::PassedLink(path)) => {
            passed_link(path);
            Ok(None)
        }
        Ok(Found::Rejected(path)) => failed(rejected(path, pass)),
        Err(e) => failed(walk_error(e)),
    }
}

/// Runs `handle` over one walk entry for non-streaming runs, returning
/// `None` for a passed-over symlink after a note on stderr.
fn outcome_of<F>(
    handle: &F,
    entry: &Result<Found, ignore::Error>,
    pass: Pass,
) -> Option<FileOutcome>
where
    F: Fn(&Path, PySourceType) -> FileOutcome,
{
    match entry {
        Ok(Found::Formattable(path, source_type)) => Some(handle(path, *source_type)),
        Ok(Found::PassedLink(path)) => {
            passed_link(path);
            None
        }
        Ok(Found::Rejected(path)) => Some(rejected(path, pass)),
        Err(e) => Some(walk_error(e)),
    }
}

/// Reports a symlink the walk passed over.
fn passed_link(path: &Path) {
    eprintln!("note: passed over the symlink {}", path.display());
}

/// Fails a named path the walk rejected, with an error naming the
/// subcommand of `pass`.
fn rejected(path: &Path, pass: Pass) -> FileOutcome {
    failed(
        ExitStatus::ConfigError,
        format_args!(
            "cannot {} `{}`, which is not a `.py`, `.pyi`, `.pyw`, or `.ipynb` file",
            pass.subcommand(),
            path.display(),
        ),
    )
}

fn walk_error<E: std::fmt::Display>(err: E) -> FileOutcome {
    failed(ExitStatus::ConfigError, format_args!("cannot walk: {err}"))
}

#[cfg(test)]
mod tests {
    use std::{
        assert_matches,
        time::{Duration, Instant},
    };

    use tempfile::TempDir;

    use super::*;
    use crate::testing::formattable;

    const CHECK: Pass = Pass::Diagnose { validate: false };

    /// Seeds `dir` with a script and a module, returning both with the
    /// script named first.
    fn script_and_module(dir: &TempDir) -> [PathBuf; 2] {
        let named = ["script", "a.py"].map(|name| dir.path().join(name));
        for path in &named {
            fs_err::write(path, "x = 1\n").expect("seeds the file");
        }
        named
    }

    /// Seeds `dir` with one module per name and returns the walk order
    /// the driver hands them back in.
    fn seeded(dir: &TempDir, names: &[&str]) -> Vec<PathBuf> {
        for name in names {
            fs_err::write(dir.path().join(name), "x = 1\n").expect("seeds the module");
        }
        formattable(&[dir.path().to_path_buf()])
    }

    #[test]
    fn a_slow_first_slot_bounds_work_and_a_broken_pipe_stops_the_walk() {
        let dir = TempDir::new().expect("tempdir");
        let window = window();
        let paths: Vec<_> = (0..window * 3)
            .map(|n| {
                let file = dir.path().join(format!("{n}.py"));
                fs_err::write(&file, "").expect("seed");
                file
            })
            .collect();
        let started = AtomicUsize::new(0);
        let later_slot = std::sync::OnceLock::new();
        let unstopped = AtomicBool::new(false);
        let result = stream_paths(
            &paths,
            CHECK,
            |path, _, stopped| {
                started.fetch_add(1, Ordering::Relaxed);
                if path != paths[0] {
                    let _ = later_slot.set(());
                    // A file still in flight when delivery fails sees the flag.
                    let deadline = Instant::now() + Duration::from_secs(10);
                    while !stopped.load(Ordering::Acquire) && Instant::now() < deadline {
                        std::thread::yield_now();
                    }
                    unstopped.fetch_or(!stopped.load(Ordering::Acquire), Ordering::Relaxed);
                } else if rayon::current_num_threads() > 1 {
                    later_slot.wait();
                }
                Ok((
                    FileOutcome::Failed(ExitStatus::Clean),
                    path.file_name().expect("name").as_encoded_bytes().to_vec(),
                ))
            },
            |block| {
                assert_eq!(block, b"0.py");
                Err(std::io::Error::from(std::io::ErrorKind::BrokenPipe).into())
            },
        );
        assert_eq!(
            result
                .expect_err("writer failed")
                .downcast::<std::io::Error>()
                .expect("I/O error")
                .kind(),
            std::io::ErrorKind::BrokenPipe
        );
        assert!(started.load(Ordering::Relaxed) <= window);
        assert!(!unstopped.load(Ordering::Relaxed));
    }

    #[test]
    fn the_window_holds_at_least_32_files_per_thread() {
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(2)
            .build()
            .expect("a pool");
        assert!(pool.install(window) >= 64);
    }

    #[test]
    fn a_walk_schedules_no_more_than_its_window_ahead_of_the_writer() {
        let dir = TempDir::new().expect("tempdir");
        let window = window();
        let paths: Vec<_> = (0..window * 3)
            .map(|n| {
                let file = dir.path().join(format!("{n}.py"));
                fs_err::write(&file, "").expect("seed");
                file
            })
            .collect();
        let started = AtomicUsize::new(0);
        let mut ahead = None;
        stream_paths(
            &paths,
            CHECK,
            |_, _, _| {
                started.fetch_add(1, Ordering::SeqCst);
                Ok((FileOutcome::Failed(ExitStatus::Clean), Vec::new()))
            },
            |_| {
                ahead.get_or_insert_with(|| {
                    // The pool takes injected jobs in order, so every file
                    // scheduled so far is taken once the join returns, and
                    // finished once each worker has run the broadcast.
                    rayon::join(|| (), || ());
                    rayon::broadcast(|_| ());
                    started.load(Ordering::SeqCst)
                });
                Ok(())
            },
        )
        .expect("the walk streams");
        assert_eq!(ahead, Some(window));
        assert_eq!(started.load(Ordering::SeqCst), paths.len());
    }

    #[test]
    fn process_paths_handles_every_file_of_a_long_walk() {
        let dir = TempDir::new().expect("a temporary directory");
        let names: Vec<String> = (0..64).map(|n| format!("m{n:02}.py")).collect();
        let order = seeded(&dir, &names.iter().map(String::as_str).collect::<Vec<_>>());
        let seen = std::sync::Mutex::new(Vec::new());

        let outcomes = process_paths(&[dir.path().to_path_buf()], CHECK, |path, _| {
            seen.lock()
                .expect("the lock holds")
                .push(path.to_path_buf());
            FileOutcome::Failed(ExitStatus::Clean)
        });

        let mut handled = seen.into_inner().expect("the lock holds");
        handled.sort();
        let mut expected = order;
        expected.sort();
        assert_eq!(outcomes.len(), expected.len());
        assert_eq!(handled, expected);
    }

    #[test]
    fn process_paths_fails_a_rejected_path_and_runs_the_rest() {
        let dir = TempDir::new().expect("a temporary directory");

        let outcomes = process_paths(&script_and_module(&dir), CHECK, |_, _| {
            FileOutcome::Failed(ExitStatus::Clean)
        });

        assert_matches!(
            outcomes.as_slice(),
            [
                FileOutcome::Failed(ExitStatus::ConfigError),
                FileOutcome::Failed(ExitStatus::Clean),
            ]
        );
    }

    #[test]
    fn stream_paths_fails_a_rejected_path_without_a_block() {
        let dir = TempDir::new().expect("a temporary directory");
        let mut written = Vec::new();

        let outcomes = stream_paths(
            &script_and_module(&dir),
            CHECK,
            |_, _, _| Ok((FileOutcome::Failed(ExitStatus::Clean), b"block".to_vec())),
            |block| {
                written.push(block.to_vec());
                Ok(())
            },
        )
        .expect("the walk streams");

        assert_eq!(written, [Vec::new(), b"block".to_vec()]);
        assert_matches!(
            outcomes.as_slice(),
            [
                FileOutcome::Failed(ExitStatus::ConfigError),
                FileOutcome::Failed(ExitStatus::Clean),
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn stream_paths_passes_over_a_symlink_without_a_block() {
        let dir = TempDir::new().expect("a temporary directory");
        seeded(&dir, &["a.py"]);
        std::os::unix::fs::symlink(dir.path().join("a.py"), dir.path().join("link.py"))
            .expect("links to the module");
        let mut blocks = 0;

        let outcomes = stream_paths(
            &[dir.path().to_path_buf()],
            CHECK,
            |_, _, _| Ok((FileOutcome::Failed(ExitStatus::Clean), Vec::new())),
            |_| {
                blocks += 1;
                Ok(())
            },
        )
        .expect("the walk streams");

        assert_eq!(blocks, 1);
        assert_eq!(outcomes.len(), 1);
    }

    #[test]
    fn stream_paths_returns_the_writers_failure() {
        let dir = TempDir::new().expect("a temporary directory");
        seeded(&dir, &["a.py"]);

        let result = stream_paths(
            &[dir.path().to_path_buf()],
            CHECK,
            |_, _, _| Ok((FileOutcome::Failed(ExitStatus::Clean), b"block".to_vec())),
            |_| Err(anyhow::anyhow!("the writer declined")),
        );

        assert_eq!(
            result.expect_err("the writer failure surfaces").to_string(),
            "the writer declined",
        );
    }

    #[test]
    fn stream_paths_writes_each_block_in_walker_order() {
        let dir = TempDir::new().expect("a temporary directory");
        let order = seeded(&dir, &["a.py", "b.py", "c.py", "d.py"]);
        let mut written = Vec::new();

        let outcomes = stream_paths(
            &[dir.path().to_path_buf()],
            CHECK,
            |path, _, _| {
                Ok((
                    FileOutcome::Failed(ExitStatus::Clean),
                    path.display().to_string().into_bytes(),
                ))
            },
            |block| {
                written.push(String::from_utf8(block.to_vec()).expect("the block is UTF-8"));
                Ok(())
            },
        )
        .expect("the walk streams");

        let expected: Vec<String> = order.iter().map(|p| p.display().to_string()).collect();
        assert_eq!(written, expected);
        assert_eq!(outcomes.len(), expected.len());
    }

    #[test]
    fn walk_error_returns_failed_with_config_error() {
        let outcome = walk_error("synthetic walk failure");
        assert_matches!(outcome, FileOutcome::Failed(ExitStatus::ConfigError));
    }

    #[test]
    fn process_paths_preserves_deterministic_order_across_varied_sizes() {
        let dir = TempDir::new().expect("a temporary directory");
        fs_err::write(dir.path().join("a.py"), "a = 1\n").expect("seeds a");
        fs_err::write(dir.path().join("b.py"), "b = '01234567890123456789'\n").expect("seeds b");
        fs_err::write(dir.path().join("c.py"), "c = 3\n").expect("seeds c");
        let named = [
            dir.path().join("script"),
            dir.path().join("a.py"),
            dir.path().join("b.py"),
            dir.path().join("c.py"),
        ];
        fs_err::write(&named[0], "ignored").expect("seeds script");

        let outcomes = process_paths(&named, CHECK, |path, _| {
            let name = path.file_name().expect("file name").to_string_lossy();
            let status = match name.as_ref() {
                "a.py" => ExitStatus::Clean,
                "b.py" => ExitStatus::FormatChange,
                "c.py" => ExitStatus::LintViolation,
                _ => unreachable!("unexpected path"),
            };
            FileOutcome::Failed(status)
        });

        assert_matches!(
            outcomes.as_slice(),
            [
                FileOutcome::Failed(ExitStatus::ConfigError),
                FileOutcome::Failed(ExitStatus::Clean),
                FileOutcome::Failed(ExitStatus::FormatChange),
                FileOutcome::Failed(ExitStatus::LintViolation),
            ]
        );
    }

    #[test]
    fn process_paths_runs_a_single_file_outside_the_rayon_pool() {
        use std::sync::atomic::AtomicBool;

        let dir = TempDir::new().expect("a temporary directory");
        seeded(&dir, &["only.py"]);
        let inside_rayon = AtomicBool::new(true);

        let outcomes = process_paths(&[dir.path().to_path_buf()], CHECK, |_, _| {
            inside_rayon.store(rayon::current_thread_index().is_some(), Ordering::Relaxed);
            FileOutcome::Failed(ExitStatus::Clean)
        });

        assert_eq!(outcomes.len(), 1);
        assert!(!inside_rayon.load(Ordering::Relaxed));
    }

    #[test]
    fn schedule_largest_first_orders_descending_and_breaks_ties_by_slot() {
        let dir = TempDir::new().expect("a temporary directory");
        fs_err::write(dir.path().join("small.py"), "a = 1\n").expect("seeds small");
        fs_err::write(dir.path().join("large.py"), "x = '01234567890123456789'\n")
            .expect("seeds large");
        fs_err::write(dir.path().join("equal.py"), "b = 2\n").expect("seeds equal");

        let entries = walker::walk_sized(&[dir.path().to_path_buf()]);
        let expected_ties: Vec<String> = entries
            .iter()
            .filter_map(|entry| match entry.found.as_ref().expect("entry") {
                Found::Formattable(path, _) if entry.size == 6 => Some(
                    path.file_name()
                        .expect("file name")
                        .to_string_lossy()
                        .into_owned(),
                ),
                _ => None,
            })
            .collect();
        let scheduled = schedule_largest_first(entries);
        let names: Vec<String> = scheduled
            .iter()
            .map(|(_, entry)| match entry.found.as_ref().expect("entry") {
                Found::Formattable(path, _) => path
                    .file_name()
                    .expect("file name")
                    .to_string_lossy()
                    .into_owned(),
                other => unreachable!("unexpected entry: {other:?}"),
            })
            .collect();

        assert_eq!(names[0], "large.py");
        assert_eq!(&names[1..], expected_ties.as_slice());
    }

    #[test]
    fn stream_paths_runs_a_single_file_outside_the_rayon_pool() {
        use std::sync::atomic::AtomicBool;

        let dir = TempDir::new().expect("a temporary directory");
        seeded(&dir, &["only.py"]);
        let inside_rayon = AtomicBool::new(true);

        stream_paths(
            &[dir.path().to_path_buf()],
            CHECK,
            |_, _, _| {
                inside_rayon.store(rayon::current_thread_index().is_some(), Ordering::Relaxed);
                Ok((FileOutcome::Failed(ExitStatus::Clean), Vec::new()))
            },
            |_| Ok(()),
        )
        .expect("the walk streams");

        assert!(!inside_rayon.load(Ordering::Relaxed));
    }
}
