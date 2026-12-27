//! Tests of the result cache across runs and of the `cache` subcommand.

use std::{path::Path, time::Duration};

use rstest::rstest;
use tempfile::tempdir;

use crate::{
    ALIGNS, CHECK_JSON, COLLAPSING_DICT, LINT_ONLY, TWO_CODE_CELLS, UNALIGNED, assert_stderr_has,
    assert_stdout_has, fixture, prose, prose_isolated, prose_with_cache, run_fixture,
    sibling_projects, stderr_utf8, stdout_utf8, summary_line, warmed_by, write_pyproject,
};

/// How long a run waiting on a held lock may take before the test kills it.
const HUNG: Duration = Duration::from_secs(60);

#[test]
fn cache_evicts_back_under_its_cap_once_a_run_ends() {
    let (dir, path) = fixture("a.py", UNALIGNED);
    write_pyproject(dir.path(), "[tool.prose.cache]\nmax-size-mib = 1\n");
    let (mut cmd, cache_dir) = prose_isolated();
    prose_with_cache(cache_dir.path())
        .args(["cache", "info"])
        .assert()
        .success();
    let generation = generation(cache_dir.path());
    pad_with_entries(&generation);

    cmd.current_dir(dir.path())
        .arg("check")
        .arg(&path)
        .assert()
        .code(1);

    assert!(cache_bytes(&generation) <= 1024 * 1024);
}

#[rstest]
#[case::a_module("ab.py", UNALIGNED)]
#[case::a_collapsing_literal("collapse.py", COLLAPSING_DICT)]
#[case::a_notebook("nb.ipynb", &TWO_CODE_CELLS)]
fn cache_hit_renders_like_a_cold_run(#[case] name: &str, #[case] source: &str) {
    let (_dir, path) = fixture(name, source);
    assert_warm_run_matches_cold(&[&path]);
}

#[test]
fn cache_hits_when_a_selection_is_repeated() {
    let (_dir, path) = fixture("repeat.py", UNALIGNED);
    let (mut warm, _cache) = warmed_by(&path, &["check", "--select", "align-equals"], 1);

    let assert = warm
        .args(["--verbose", "check", "--select", "align-equals"])
        .arg(&path)
        .assert();

    assert_stderr_has(&assert, "1 hits, 0 misses");
}

#[test]
fn cache_info_subcommand_prints_path_and_counts() {
    let (mut cmd, _cache_dir) = prose_isolated();
    let assert = cmd.args(["cache", "info"]).assert().success();
    let out = stdout_utf8(&assert);
    assert!(out.contains("path:"), "stdout was {out:?}");
    assert!(out.contains("entries: 0"));
    assert!(out.contains("bytes: 0"));
}

#[test]
fn cache_invalidates_on_config_change() {
    let (project, py) = fixture("clean.py", "x = 1\n");
    let (mut warm, _cache) = warmed_by(&py, &["check"], 0);

    write_pyproject(project.path(), "[tool.prose]\ncode-line-length = 100\n");
    let assert = warm
        .args(["--verbose", "check"])
        .arg(&py)
        .assert()
        .success();
    assert_stderr_has(&assert, "0 hits, 1 misses");
}

#[test]
fn cache_keys_a_diff_apart_from_a_check() {
    let (_dir, path) = fixture("misaligned.py", UNALIGNED);
    let (mut warm, cache) = warmed_by(&path, &["check"], 1);
    warm.args(["format", "--diff"]).arg(&path).assert().code(1);

    let assert = prose_with_cache(cache.path())
        .args(["cache", "info"])
        .assert()
        .success();

    assert_stdout_has(&assert, "entries: 2");
}

#[test]
fn cache_keys_each_file_against_its_governing_config() {
    let parent = tempdir().expect("tempdir");
    let (suppressed, flagged) = sibling_projects(&parent, UNALIGNED);

    let out = assert_warm_run_matches_cold(&[&suppressed, &flagged]);

    let summary = summary_line(&out);
    assert_eq!(summary["files_visited"], 2);
    assert_eq!(summary["files_changed"], 1);
}

#[test]
fn cache_misses_a_diff_run_landing_on_a_check_entry() {
    let (_dir, path) = fixture("misaligned.py", UNALIGNED);
    let (mut warm, _cache) = warmed_by(&path, &["check"], 1);

    let assert = warm
        .args(["--verbose", "format", "--diff"])
        .arg(&path)
        .assert()
        .code(1);

    assert_stderr_has(&assert, "0 hits, 1 misses");
    assert_stdout_has(&assert, "@@");
}

#[rstest]
#[case::narrow_select_after_full_set(&[], &["--select", "alphabetize-siblings"])]
#[case::ignore_after_full_set(&[], &["--ignore", "align-equals"])]
#[case::full_set_after_narrow_select(&["--select", "alphabetize-siblings"], &[])]
fn cache_misses_when_selection_changes_between_runs(
    #[case] seed_filter: &[&str],
    #[case] query_filter: &[&str],
) {
    let (_dir, path) = fixture("reselect.py", UNALIGNED);
    assert_reselect_misses(seed_filter, query_filter, &path);
}

/// Warms an isolated cache with a `format` of a fresh `name` holding
/// `source`, then asserts a `check` of the landed bytes reads the entry
/// the format stored and renders as a cold `check` does.
#[rstest]
#[case::rewritten("misaligned.py", UNALIGNED, 0)]
#[case::settled("settled.py", "x = 1\n", 0)]
#[case::linted("lint_only.py", LINT_ONLY, 2)]
fn cache_serves_a_check_after_format_from_the_settled_entry(
    #[case] name: &str,
    #[case] source: &str,
    #[case] code: i32,
) {
    let (_dir, path) = fixture(name, source);
    let (mut warm, _cache) = warmed_by(&path, &["format"], code);

    let hit = warm.args(["--verbose", "check"]).arg(&path).assert();
    let cold = prose().args(["check", "--no-cache"]).arg(&path).assert();

    assert_eq!(hit.get_output().stdout, cold.get_output().stdout);
    assert_eq!(hit.get_output().status, cold.get_output().status);
    assert_stderr_has(&hit, "1 hits, 0 misses");
}

/// Seeds an isolated cache with one `format --diff` over a fresh fixture
/// holding `source`, then asserts the warm run reproduces the cold patch
/// byte for byte and reports the hit.
#[rstest]
#[case::a_module("misaligned.py", UNALIGNED)]
#[case::a_notebook("nb.ipynb", ALIGNS)]
fn cache_serves_a_warm_diff_from_its_own_entry(#[case] name: &str, #[case] source: &str) {
    let (_dir, path) = fixture(name, source);
    let (mut warm, _cache) = warmed_by(&path, &["format", "--diff"], 1);

    let hit = warm
        .args(["--verbose", "format", "--diff"])
        .arg(&path)
        .assert()
        .code(1);
    let cold = prose()
        .args(["format", "--diff", "--no-cache"])
        .arg(&path)
        .assert()
        .code(1);

    assert_eq!(
        hit.get_output().stdout,
        cold.get_output().stdout,
        "a warm diff must reproduce the cold patch byte for byte",
    );
    assert_stderr_has(&hit, "1 hits, 0 misses");
}

#[test]
fn cache_serves_a_warm_diff_of_surviving_lint() {
    let (_dir, path) = fixture("lint_only.py", LINT_ONLY);
    let (mut warm, _cache) = warmed_by(&path, &["format", "--diff"], 2);

    let hit = warm
        .args(["--verbose", "format", "--diff"])
        .arg(&path)
        .assert()
        .code(2);

    assert_stderr_has(&hit, "1 hits, 0 misses");
    assert_stderr_has(&hit, "lint diagnostic not shown");
}

#[test]
fn cache_stores_only_the_entries_a_write_back_leaves_reachable() {
    let (dir, _changed) = fixture("changed.py", UNALIGNED);
    fs_err::write(dir.path().join("settled.py"), "x = 1\n").expect("writes");
    let (mut cmd, cache_dir) = prose_isolated();
    cmd.arg("format").arg(dir.path()).assert().success();

    let assert = prose_with_cache(cache_dir.path())
        .args(["cache", "info"])
        .assert()
        .success();

    assert_stdout_has(&assert, "entries: 4");
}

#[rstest]
fn cache_subcommand_exits_zero_and_reports_count(#[values("clean", "compact")] subcommand: &str) {
    let (mut cmd, _cache_dir) = prose_isolated();
    let assert = cmd.args(["cache", subcommand]).assert().success();
    let out = stdout_utf8(&assert);
    assert!(out.starts_with("removed "), "stdout was {out:?}");
    assert!(out.contains("entries"));
    assert!(out.contains("bytes"));
}

#[test]
fn cache_write_back_storing_nothing_leaves_an_over_cap_directory_alone() {
    let (dir, path) = fixture("nb.ipynb", ALIGNS);
    write_pyproject(dir.path(), "[tool.prose.cache]\nmax-size-mib = 1\n");
    let (mut seed, cache_dir) = prose_isolated();
    seed.current_dir(dir.path())
        .arg("check")
        .arg(&path)
        .assert()
        .code(1);
    let generation = generation(cache_dir.path());
    pad_with_entries(&generation);
    let padded = cache_bytes(&generation);
    fs_err::write(&path, ALIGNS).expect("restores the unformatted bytes");

    prose_with_cache(cache_dir.path())
        .current_dir(dir.path())
        .arg("format")
        .arg(&path)
        .assert()
        .success();

    assert!(
        cache_bytes(&generation) >= padded,
        "a write-back run whose every rewrite went unstored must not sweep",
    );
    assert!(
        (0..4_u32).all(|slot| generation.join(format!("{slot:064x}")).exists()),
        "the padded entries survive, the run having stored nothing to evict for",
    );
}

#[test]
fn cache_writes_a_warm_rewrite_a_diff_run_recorded() {
    let (_dir, path) = fixture("misaligned.py", UNALIGNED);
    let (mut warm, _cache) = warmed_by(&path, &["format", "--diff"], 1);

    let assert = warm
        .args(["--verbose", "format"])
        .arg(&path)
        .assert()
        .success();

    assert_stderr_has(&assert, "1 hits, 0 misses");
    let (_cold_dir, cold) = fixture("misaligned.py", UNALIGNED);
    prose()
        .args(["format", "--no-cache"])
        .arg(&cold)
        .assert()
        .success();
    assert_eq!(
        fs_err::read_to_string(&path).expect("reads the warm rewrite"),
        fs_err::read_to_string(&cold).expect("reads the cold rewrite"),
    );
}

#[test]
fn cache_writes_back_a_settled_file_from_its_own_entry() {
    let (_dir, path) = fixture("settled.py", "x = 1\n");
    let (mut warm, _cache) = warmed_by(&path, &["format"], 0);

    let assert = warm
        .args(["--verbose", "format"])
        .arg(&path)
        .assert()
        .success();

    assert_stderr_has(&assert, "1 hits, 0 misses");
}

#[test]
fn verbose_flag_prints_cache_telemetry_to_stderr() {
    let assert = run_fixture("clean.py", "x = 1\n", &["--verbose", "check"]).success();

    assert_stderr_has(&assert, "cache:");
    assert_stderr_has(&assert, "files");
}

#[test]
fn verbose_flag_with_no_cache_reports_bypassed() {
    let assert =
        run_fixture("clean.py", "x = 1\n", &["--verbose", "check", "--no-cache"]).success();

    assert_stderr_has(&assert, "cache: bypassed");
}

/// Seeds an isolated cache by checking `path` under `seed_filter`, then
/// re-checks it under `query_filter` against the warm cache and asserts
/// the output matches a `--no-cache` run of the same query, so the
/// seed's selection never replays under the query's.
fn assert_reselect_misses(seed_filter: &[&str], query_filter: &[&str], path: &Path) {
    let (mut seed, cache_dir) = prose_isolated();
    let _ = seed.args(CHECK_JSON).args(seed_filter).arg(path).assert();

    let warm = prose_with_cache(cache_dir.path())
        .args(CHECK_JSON)
        .args(query_filter)
        .arg(path)
        .assert();
    let cold = prose()
        .args(CHECK_JSON)
        .arg("--no-cache")
        .args(query_filter)
        .arg(path)
        .assert();

    assert_eq!(
        warm.get_output().stdout,
        cold.get_output().stdout,
        "warm reselect must match a no-cache run",
    );
}

/// Runs `check` twice against one isolated cache, asserts the warm
/// run reproduces the cold stdout byte for byte, and returns it.
fn assert_warm_run_matches_cold(paths: &[&Path]) -> String {
    let (mut cold_cmd, cache_dir) = prose_isolated();
    let cold = cold_cmd.args(CHECK_JSON).args(paths).assert().code(1);
    let warm = prose_with_cache(cache_dir.path())
        .args(CHECK_JSON)
        .args(paths)
        .assert()
        .code(1);

    assert_eq!(cold.get_output().stdout, warm.get_output().stdout);
    stdout_utf8(&warm).to_owned()
}

fn generation(store: &Path) -> std::path::PathBuf {
    fs_err::read_dir(store)
        .expect("read_dir")
        .flatten()
        .find(|entry| entry.path().is_dir())
        .expect("a generation directory")
        .path()
}

#[rstest]
#[case::its_own_generation(None)]
#[case::an_earlier_generation(Some("prose-0000000000000000"))]
fn cache_clean_names_a_generation_it_cannot_lock(#[case] earlier: Option<&str>) {
    let (mut cmd, cache) = prose_isolated();
    cmd.args(["cache", "info"]).assert().success();
    let held = earlier.map_or_else(
        || generation(cache.path()),
        |name| earlier_generation(cache.path(), name),
    );
    let _lock = hold_lock(&held);

    let assert = prose_with_cache(cache.path())
        .args(["cache", "clean"])
        .timeout(HUNG)
        .assert()
        .code(4);

    assert_stderr_has(&assert, &held.display().to_string());
    assert_eq!(stdout_utf8(&assert), "");
}

/// Backdating a directory opens it as a file, which Windows refuses.
#[cfg(unix)]
#[rstest]
#[case::compact("compact", "cache eviction")]
#[case::info("info", "cache info")]
fn cache_subcommand_warns_of_a_generation_it_cannot_lock(
    #[case] subcommand: &str,
    #[case] label: &str,
) {
    let (mut cmd, cache) = prose_isolated();
    cmd.args(["cache", "info"]).assert().success();
    let held = earlier_generation(cache.path(), "prose-0000000000000000");
    fs_err::File::open(&held)
        .expect("opens the generation")
        .set_modified(std::time::SystemTime::now() - Duration::from_hours(24))
        .expect("backdates the generation");
    let _lock = hold_lock(&held);

    let assert = prose_with_cache(cache.path())
        .args(["cache", subcommand])
        .timeout(HUNG)
        .assert()
        .success();

    let warning = format!(
        "warning: {label}: {}: another process holds the lock",
        held.display()
    );
    assert_stderr_has(&assert, &warning);
}

#[rstest]
#[case::check("check", 1)]
#[case::format("format", 0)]
fn a_run_goes_on_uncached_where_another_process_holds_the_lock(
    #[case] subcommand: &str,
    #[case] code: i32,
) {
    let (dir, _) = fixture("a.py", UNALIGNED);
    fs_err::write(dir.path().join("b.py"), UNALIGNED).expect("a second module");
    let (mut cmd, cache) = prose_isolated();
    cmd.args(["cache", "info"]).assert().success();
    let held = generation(cache.path());
    let _lock = hold_lock(&held);

    let assert = prose_with_cache(cache.path())
        .arg(subcommand)
        .arg(dir.path())
        .timeout(HUNG)
        .assert()
        .code(code);

    let warning = format!("warning: cache disabled: {}", held.display());
    assert_eq!(stderr_utf8(&assert).matches(&warning).count(), 1);
}

#[test]
fn concurrent_formatters_share_one_ledger_through_rotation() {
    let (mut cmd, cache) = prose_isolated();
    cmd.args(["cache", "info"]).assert().success();
    let ledger = generation(cache.path()).join("own-output");
    fs_err::write(&ledger, vec![0; 1 << 20]).expect("oversized ledger");
    let dir = tempdir().expect("dir");
    std::thread::scope(|scope| {
        for worker in 0..4 {
            let path = dir.path().join(format!("module{worker}.py"));
            fs_err::write(&path, UNALIGNED).expect("write input");
            let mut cmd = prose_with_cache(cache.path());
            scope.spawn(move || {
                cmd.args(["format"]).arg(path).assert().success();
            });
        }
    });
    let bytes = fs_err::read(&ledger).expect("read ledger");
    assert_eq!(bytes.len(), 4 * 32);
    assert_eq!(
        bytes
            .as_chunks::<32>()
            .0
            .iter()
            .collect::<std::collections::HashSet<_>>()
            .len(),
        4
    );
}

#[test]
fn a_format_run_that_fails_on_one_file_marks_every_file_it_rewrote() {
    let (dir, _) = fixture("a.py", UNALIGNED);
    fs_err::write(dir.path().join("b.py"), UNALIGNED).expect("a second module");
    fs_err::write(dir.path().join("broken.py"), "x = (\n").expect("an unparsable module");
    let (mut cmd, cache) = prose_isolated();

    cmd.arg("format").arg(dir.path()).assert().failure();

    let ledger = generation(cache.path()).join("own-output");
    assert_eq!(fs_err::metadata(ledger).expect("ledger").len(), 2 * 32);
}

#[test]
fn a_warm_rewrite_that_stores_no_entry_is_still_marked() {
    let (_dir, path) = fixture("misaligned.py", UNALIGNED);
    let (mut warm, cache) = warmed_by(&path, &["format", "--diff"], 1);
    let ledger = generation(cache.path()).join("own-output");
    assert!(!ledger.exists());

    warm.arg("format").arg(&path).assert().success();

    assert_eq!(fs_err::metadata(ledger).expect("ledger").len(), 32);
}

/// Kills a run on one thread as it reads a FIFO for the config of its
/// smallest file, which it reaches after rewriting every larger one.
#[cfg(unix)]
#[test]
fn a_run_after_a_killed_one_formats_the_rest_and_holds_the_entry_cap() {
    use crate::{project, rewrite_fixture};

    let source = format!("{UNALIGNED}y = 3\n");
    let (_, formatted) = rewrite_fixture("m.py", &source, &["format"]);
    let dir = project("[tool.prose.cache]\nmax-entries = 2\n");
    let rewritten = ["a.py", "b.py", "c.py"].map(|name| dir.path().join(name));
    for path in &rewritten {
        fs_err::write(path, &source).expect("writes a module");
    }
    let nested = dir.path().join("nested");
    fs_err::create_dir(&nested).expect("a nested folder");
    let last = nested.join("d.py");
    fs_err::write(&last, UNALIGNED).expect("writes the last module");
    let config = nested.join("prose.toml");
    std::process::Command::new("mkfifo")
        .arg(&config)
        .status()
        .expect("makes the FIFO");
    let cache = tempdir().expect("cache");

    let mut killed = std::process::Command::new(env!("CARGO_BIN_EXE_prose"))
        .arg("format")
        .arg(dir.path())
        .current_dir(dir.path())
        .env("PROSE_CACHE_DIR", cache.path())
        .env("RAYON_NUM_THREADS", "1")
        .spawn()
        .expect("starts the run");
    let (sender, receiver) = std::sync::mpsc::channel();
    let fifo = config.clone();
    std::thread::spawn(move || sender.send(fs_err::OpenOptions::new().write(true).open(fifo)));
    let reached = receiver.recv_timeout(HUNG);
    killed.kill().expect("kills the run");
    killed.wait().expect("reaps the run");
    reached
        .expect("the run reads the FIFO")
        .expect("opens the FIFO");

    let generation = generation(cache.path());
    assert!(entries_in(&generation) > 2);
    assert!(!generation.join("own-output").exists());
    for path in &rewritten {
        assert_eq!(fs_err::read_to_string(path).expect("reads"), formatted);
    }
    assert_eq!(fs_err::read_to_string(&last).expect("reads"), UNALIGNED);
    fs_err::remove_file(&config).expect("removes the FIFO");

    let assert = prose_with_cache(cache.path())
        .current_dir(dir.path())
        .args(["--verbose", "format"])
        .arg(dir.path())
        .assert()
        .success();

    assert_stderr_has(&assert, "3 hits, 1 misses");
    prose()
        .args(["check", "--no-cache"])
        .arg(dir.path())
        .assert()
        .success();
    assert!(entries_in(&generation) <= 2);
    let ledger = fs_err::metadata(generation.join("own-output")).expect("ledger");
    assert_eq!(ledger.len(), 32);
}

#[cfg(unix)]
#[test]
fn failed_write_back_does_not_mark_or_cache_unwritten_bytes() {
    use std::{fs::Permissions, os::unix::fs::PermissionsExt};
    let (_dir, path) = fixture("readonly.py", UNALIGNED);
    fs_err::set_permissions(&path, Permissions::from_mode(0o444)).expect("read-only");
    let (mut cmd, cache) = prose_isolated();
    cmd.arg("format").arg(&path).assert().code(4);
    assert_eq!(fs_err::read_to_string(&path).expect("original"), UNALIGNED);
    assert!(!generation(cache.path()).join("own-output").exists());
    let info = prose_with_cache(cache.path())
        .args(["cache", "info"])
        .assert()
        .success();
    assert_stdout_has(&info, "entries: 0");
}

/// Creates a marked generation named `name` in `store`, beside the one the
/// binary already made there.
fn earlier_generation(store: &Path, name: &str) -> std::path::PathBuf {
    let marker = generation(store).join(".prose-cache");
    let dir = store.join(name);
    fs_err::create_dir(&dir).expect("an earlier generation");
    fs_err::copy(marker, dir.join(".prose-cache")).expect("marker");
    dir
}

/// Holds the exclusive lock on the marker of the generation at `dir` until
/// the returned handle drops.
fn hold_lock(dir: &Path) -> fs_err::File {
    let marker = fs_err::OpenOptions::new()
        .read(true)
        .write(true)
        .open(dir.join(".prose-cache"))
        .expect("opens the marker");
    marker.file().lock().expect("locks the marker");
    marker
}

/// Sums the bytes of every file in `dir`, the measure the cache's size
/// cap governs.
fn cache_bytes(dir: &Path) -> u64 {
    fs_err::read_dir(dir)
        .expect("read_dir")
        .flatten()
        .filter_map(|entry| entry.metadata().ok())
        .map(|meta| meta.len())
        .sum()
}

/// Counts the files in `dir` named the way a cache key is.
#[cfg(unix)]
fn entries_in(dir: &Path) -> usize {
    fs_err::read_dir(dir)
        .expect("read_dir")
        .flatten()
        .filter(|entry| entry.file_name().len() == 64)
        .count()
}

/// Pads `dir` with four half-megabyte entries named the way a cache key
/// is.
fn pad_with_entries(dir: &Path) {
    let filler = vec![b'x'; 512 * 1024];
    for slot in 0..4_u32 {
        fs_err::write(dir.join(format!("{slot:064x}")), &filler).expect("writes");
    }
}
