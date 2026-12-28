"""
Pins the baseline worktree `rust:baseline` adds and `rust:delta` reads, and
that the baseline it builds there stays apart from the head's build.
"""

from collections.abc import Callable
from os              import environ
from pathlib         import Path
from pytest          import fixture, mark, param
from shutil          import rmtree
from subprocess      import CompletedProcess, run

ROOT = Path(__file__).resolve().parents[3]


@fixture
def delta(delta: Callable[..., CompletedProcess]) -> Callable[..., CompletedProcess]:
    """
    Wraps the `delta` fixture so a run of `rust/delta` adds its baseline
    worktree first, as its own step.

    Returns:
        A function running a task as the `delta` fixture does, which returns
        the baseline step's run where that fails.
    """

    def run_task(name: str, *args: str, **variables: str) -> CompletedProcess:
        """
        Runs `rust/baseline` before `rust/delta`, and the task `name` as is.
        """
        if name == "rust/delta":
            added = delta("rust/baseline", *args[:1])
            if added.returncode:
                return added
        return delta(name, *args, **variables)

    return run_task


def git(root: Path, *args: str) -> str:
    """
    Runs `git` with `args` in `root`, and returns the text it printed.
    """
    return run(
        ["git", *args],
        capture_output = True,
        check          = True,
        cwd            = root,
        text           = True
    ).stdout


def test_bake_leaves_an_existing_stage_intact(
    delta    : Callable[..., CompletedProcess],
    tmp_path : Path
):
    """
    Pins that a fresh bake cannot relabel a previous stage while leaving
    records for other widths in place.
    """
    stage = tmp_path / "stage"
    stage.mkdir()
    git(stage, "init", "-q", "-b", "delta")
    baseline = stage / ".git/baseline"
    baseline.write_text("previous\n", encoding="utf-8")
    baked = delta("rust/bake", PROSE_DELTA_STAGE=str(stage))

    assert baked.returncode != 0
    assert "stage already initialized" in baked.stderr
    assert baseline.read_text(encoding="utf-8") == "previous\n"


@mark.parametrize(
    ("visited", "counts"),
    [
        param(0, ',"rules_fired":{}', id = "no file visited"),
        param(1, "", id = "no rule counts"),
        param(1, ',"rules_fired":null', id = "null rule counts"),
        param(1, ',"rules_fired":[1]', id = "a list of counts"),
        param(1, ',"rules_fired":{"align-equals":"1"}', id = "a quoted count"),
        param(1, ',"rules_fired":{"align-equals":-1}', id = "a negative count"),
        param(1, ',"rules_fired":{"align-equals":1.5}', id = "a fractional count")
    ]
)
def test_bake_stops_on_a_summary_delta_cannot_read(
    counts   : str,
    delta    : Callable[..., CompletedProcess],
    tmp_path : Path,
    visited  : int
):
    """
    Pins that a bake stops at a width whose summary visits no file, or lacks
    the map of whole rule counts `delta` reads, and records no tree there.
    """
    (tmp_path / "clone/crate/src/formatter").write_text(
        "#!/bin/sh\n"
        f"""echo '{{"files_visited":{visited},"kind":"summary"{counts}}}'\n""",
        encoding = "utf-8"
    )
    stage = tmp_path / "stage"
    baked = delta("rust/bake", PROSE_DELTA_STAGE=str(stage))

    assert baked.returncode != 0
    assert "no summary of visited files and rule counts at width 88" in baked.stderr
    assert not (stage / ".git/base-88").exists()


@mark.parametrize("args", [param((), id="by default"), param(("main",), id="by name")])
@mark.parametrize(
    "commands",
    [
        param((), id = "branch checked out"),
        param(
            (("switch", "-q", "main"), ("restore", "-s", "feature", "crate")),
            id = "main checked out"
        )
    ]
)
def test_baseline_adds_a_missing_main_worktree(
    args     : tuple[str, ...],
    commands : tuple[tuple[str, ...], ...],
    delta    : Callable[..., CompletedProcess],
    tmp_path : Path
):
    """
    Pins that a lone clone gains a detached worktree at its `main` branch
    beside it, whichever branch it has checked out, and reports the file its
    own tree formats differently.
    """
    clone = tmp_path / "clone"
    for command in commands:
        git(clone, *command)
    finished = delta("rust/delta", *args)

    assert finished.returncode == 0
    assert "module.py" in finished.stdout.splitlines()
    assert git(tmp_path / "main", "branch", "--show-current") == ""
    assert git(tmp_path / "main", "rev-parse", "HEAD") == git(
        clone,
        "rev-parse",
        "main"
    )


@mark.parametrize(
    ("command", "name"),
    [
        param(("branch", "other", "main"), "other", id = "another branch"),
        param(("branch", "-D", "main"), "main", id = "no main branch")
    ]
)
def test_delta_adds_no_worktree_away_from_the_main_branch(
    command  : tuple[str, ...],
    delta    : Callable[..., CompletedProcess],
    name     : str,
    tmp_path : Path
):
    """
    Pins that a missing baseline naming another branch, or `main` in a clone
    holding no `main` branch, stops the run and leaves no worktree behind.
    """
    git(tmp_path / "clone", *command)

    assert delta("rust/delta", name).returncode != 0
    assert not (tmp_path / name).exists()


def test_baseline_root_adds_no_worktree(
    delta    : Callable[..., CompletedProcess],
    tmp_path : Path
):
    """
    Pins that `baseline_root` stops on a missing `main` worktree naming
    `rust:baseline`, and leaves none behind in a clone holding `main`.
    """
    script   = 'source "$1/.mise/lib/delta.bash"; baseline_root main'
    finished = run(
        ["bash", "-euc", script, "bash", str(ROOT)],
        capture_output = True,
        cwd            = tmp_path / "clone",
        text           = True
    )

    assert finished.returncode != 0
    assert "rust:baseline" in finished.stderr
    assert not (tmp_path / "main").exists()


def test_delta_builds_the_baseline_outside_a_shared_target_directory(
    delta    : Callable[..., CompletedProcess],
    tmp_path : Path
):
    """
    Pins that a `CARGO_TARGET_DIR` both trees inherit leaves the baseline a
    build of its own.
    """
    finished = delta("rust/delta", CARGO_TARGET_DIR=str(tmp_path / "shared"))

    assert finished.returncode == 0
    assert "module.py" in finished.stdout.splitlines()


def test_delta_compares_a_baked_stage_through_recorded_trees(
    delta    : Callable[..., CompletedProcess],
    tmp_path : Path
):
    """
    Pins that a baked stage compares unchanged in a later run, holds no ref
    and no linked worktree, and that the diffstat between its recorded trees
    is the one the same trees as commits produce.
    """
    stage = tmp_path / "absolute stage"
    baked = delta(
        "rust/bake",
        PROSE_DELTA_BASELINE = delta("rust/baseline").stdout.strip(),
        PROSE_DELTA_STAGE    = str(stage)
    )
    finished = delta("rust/delta", PROSE_DELTA_STAGE=str(stage))

    assert baked.returncode == 0
    assert finished.returncode == 0
    assert "module.py" in finished.stdout.splitlines()
    assert git(stage, "for-each-ref") == ""
    assert not [path for path in (stage / ".git/refs").rglob("*") if path.is_file()]
    assert git(stage, "worktree", "list", "--porcelain").count("worktree ") == 1
    assert "corpus   3 files\n" in finished.stdout
    quoted = run(
        ["bash", "-c", 'printf %q "$1"', "bash", str(stage)],
        capture_output = True,
        check          = True,
        text           = True
    ).stdout

    assert (
        f'  git -C {quoted} diff-tree -p -r "$(< {quoted}/.git/base-<width>)" \\\n'
        f'    "$(< {quoted}/.git/head-<width>)" [-- <path>]\n'
    ) in finished.stdout

    trees = [
        (stage / f".git/{side}-88").read_text(encoding="utf-8").strip()
        for side in ("base", "head")
    ]
    commits = [
        git(
            stage,
            "-c",
            "user.email=a@b.c",
            "-c",
            "user.name=a",
            "commit-tree",
            tree,
            "-m",
            "tree"
        ).strip()
        for tree in trees
    ]

    assert git(stage, "diff-tree", "-r", "--stat", *trees) == git(
        stage,
        "diff",
        "--stat",
        *commits
    )


def test_delta_preserves_ignored_sources_through_a_relative_baked_stage(
    delta    : Callable[..., CompletedProcess],
    tmp_path : Path
):
    """
    Pins that both sides of the comparison record the same Python paths even
    when the stage is relative and the corpus ignores those paths.
    """
    (tmp_path / "corpus/.gitignore").write_text("module.py\npkg/\n", encoding="utf-8")
    stage = tmp_path / "stage files"
    baked = delta(
        "rust/bake",
        PROSE_DELTA_BASELINE = delta("rust/baseline").stdout.strip(),
        PROSE_DELTA_STAGE    = "../stage files"
    )

    assert baked.returncode == 0, baked.stderr
    finished = delta("rust/delta", PROSE_DELTA_STAGE="../stage files")

    assert finished.returncode == 0, finished.stderr
    assert "module.py" in finished.stdout.splitlines()
    assert r"git -C ../stage\ files diff-tree" in finished.stdout
    for name in ("pristine", "base-88", "head-88"):
        tree = (stage / ".git" / name).read_text(encoding="utf-8").strip()
        assert git(stage, "ls-tree", "-r", "--name-only", tree).splitlines() == [
            "module.py", "pkg/inner.py", "pkg/outer.py"
        ]


def test_delta_reads_an_existing_main_worktree_as_it_stands(
    delta    : Callable[..., CompletedProcess],
    tmp_path : Path
):
    """
    Pins that a `main` worktree already beside the clone stays at the commit
    and the uncommitted edits it holds.
    """
    main = tmp_path / "main"
    git(tmp_path / "clone", "worktree", "add", "-q", "--detach", "../main", "feature")
    (main / "Cargo.toml").write_text("[profile.profiling]\n\n", encoding="utf-8")
    held     = git(main, "rev-parse", "HEAD")
    finished = delta("rust/delta", "main")

    assert finished.returncode == 0
    assert "module.py" not in finished.stdout.splitlines()
    assert git(main, "rev-parse", "HEAD") == held
    assert git(main, "status", "--porcelain") == " M Cargo.toml\n?? target/\n"


def test_delta_stops_at_a_deleted_main_worktree(
    delta    : Callable[..., CompletedProcess],
    tmp_path : Path
):
    """
    Pins that a `main` worktree the clone still lists after its directory is
    deleted stops the run on git's own message, and is not added again.
    """
    git(tmp_path / "clone", "worktree", "add", "-q", "../main", "main")
    rmtree(tmp_path / "main")
    finished = delta("rust/delta", "main")

    assert finished.returncode != 0
    assert "is a missing but already registered worktree" in finished.stderr
    assert not (tmp_path / "main").exists()


def test_delta_stops_at_a_moved_main_worktree(
    delta    : Callable[..., CompletedProcess],
    tmp_path : Path
):
    """
    Pins that a `main` worktree moved from beside the clone stops the run on
    git's own message, and keeps its branch and its staged entries.
    """
    main = tmp_path / "main"
    git(tmp_path / "clone", "worktree", "add", "-q", "../main", "main")
    (main / "new.py").write_text("x = 1\n", encoding="utf-8")
    git(main, "add", "new.py")
    moved    = main.rename(tmp_path / "moved")
    finished = delta("rust/delta", "main")

    assert finished.returncode != 0
    assert "is a missing but already registered worktree" in finished.stderr
    assert not main.exists()
    assert git(moved, "branch", "--show-current") == "main\n"
    assert git(moved, "status", "--porcelain") == "A  new.py\n"


def test_delta_writes_its_scratch_under_the_temporary_directory(
    delta    : Callable[..., CompletedProcess],
    tmp_path : Path
):
    """
    Pins that the stage, which holds each per-width extraction, is a
    `mktemp` directory of the temporary directory, and none lands in the
    project's `.cache`, which the remote runner leaves out.
    """
    assert delta("rust/delta").returncode == 0
    stage, = tmp_path.glob("prose-delta.*")
    paths  = (tmp_path / "format-paths").read_text(encoding="utf-8").splitlines()

    assert [Path(path).parent for path in paths] == [stage, stage]
    assert not (tmp_path / "clone/.cache/scratch").exists()


def test_stage_corpus_records_each_python_file_in_the_pristine_tree(tmp_path: Path):
    """
    Pins that the pristine tree holds every Python source of the corpus at
    any depth, and nothing else.
    """
    corpus, stage = tmp_path / "corpus", tmp_path / "stage"
    for name in ("a.py", "b.pyi", "c.pyw", "pkg/d.py", "pkg/e.txt", "f.md"):
        (corpus / name).parent.mkdir(exist_ok=True, parents=True)
        (corpus / name).write_text("x = 1\n", encoding="utf-8")
    stage.mkdir()
    script = 'source "$1/.mise/lib/delta.bash"; stage_corpus "$2"'
    run(
        ["bash", "-euc", script, "bash", str(ROOT), str(corpus)],
        check = True,
        env   = {**environ, "stage": str(stage)}
    )

    pristine = (stage / ".git/pristine").read_text().strip()

    assert git(stage, "ls-tree", "-r", "--name-only", pristine).splitlines() == [
        "a.py", "b.pyi", "c.pyw", "pkg/d.py"
    ]


def test_stage_corpus_stages_by_extension_past_a_corpus_gitignore(tmp_path: Path):
    """
    Pins that a `.gitignore` inside the corpus drops no Python source from
    the stage and adds no other file to it, even when Git folds case.
    """
    corpus, stage = tmp_path / "corpus", tmp_path / "stage"
    for name, text in {
        ".gitignore"   : "build/\n!notes.txt\n",
        "a.py"         : "x = 1\n",
        "build/gen.py" : "x = 1\n",
        "build/b.PY"   : "x = 1\n",
        "notes.txt"    : "x\n"
    }.items():
        (corpus / name).parent.mkdir(exist_ok=True, parents=True)
        (corpus / name).write_text(text, encoding="utf-8")
    stage.mkdir()
    script = 'source "$1/.mise/lib/delta.bash"; stage_corpus "$2"'
    run(
        ["bash", "-euc", script, "bash", str(ROOT), str(corpus)],
        check = True,
        env   = {
            **environ,
            "stage"              : str(stage),
            "GIT_CONFIG_COUNT"   : "1",
            "GIT_CONFIG_KEY_0"   : "core.ignorecase",
            "GIT_CONFIG_VALUE_0" : "true"
        }
    )

    pristine = (stage / ".git/pristine").read_text().strip()

    assert git(stage, "ls-tree", "-r", "--name-only", pristine).splitlines() == [
        "a.py", "build/gen.py"
    ]


@mark.parametrize("failed", ["ls-files", "update-index", "write-tree"])
def test_stage_corpus_returns_the_first_git_failure(failed: str, tmp_path: Path):
    """
    Pins that a caller checking the stage's exit status gets the failed Git
    command's status and no pristine tree.
    """
    corpus, stage = tmp_path / "corpus", tmp_path / "stage"
    corpus.mkdir()
    (corpus / "a.py").write_text("x = 1\n", encoding="utf-8")
    stage.mkdir()
    script = """
    source "$1/.mise/lib/delta.bash"
    git() {
      for arg; do
        [[ "$arg" != "$failed" ]] || return 42
      done
      command git "$@"
    }
    stage_corpus "$2" || exit $?
    """
    finished = run(
        ["bash", "-euc", script, "bash", str(ROOT), str(corpus)],
        capture_output = True,
        env            = {**environ, "failed": failed, "stage": str(stage)}
    )

    assert finished.returncode == 42, finished.stderr
    assert not (stage / ".git/pristine").exists()


def test_stage_corpus_stops_when_the_scratch_index_is_locked(tmp_path: Path):
    """
    Pins that a failed index update leaves no pristine tree, even when the
    caller tests the return code and Bash suspends errexit.
    """
    corpus, stage = tmp_path / "corpus", tmp_path / "stage"
    corpus.mkdir()
    (corpus / "a.py").write_text("x = 1\n", encoding="utf-8")
    stage.mkdir()
    git(stage, "init", "-q", "-b", "delta")
    (stage / ".git/corpus.index.lock").touch()
    script   = 'source "$1/.mise/lib/delta.bash"; stage_corpus "$2" || exit $?'
    finished = run(
        ["bash", "-euo", "pipefail", "-c", script, "bash", str(ROOT), str(corpus)],
        capture_output = True,
        env            = {**environ, "stage": str(stage)}
    )

    assert finished.returncode != 0
    assert not (stage / ".git/pristine").exists()
