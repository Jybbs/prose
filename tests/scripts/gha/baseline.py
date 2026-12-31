"""
Pins when `gha:baseline` serves a restored stage and when it bakes again,
and that a baseline baked in place and the head `rust:delta` then formats
with each come from a build of their own.

The row serves a complete stage baked at the parent, or at an earlier commit
whose bake inputs match the parent's, while the head leaves the bake's own
code unchanged. It bakes again, naming the reason, where any of these fails,
no stage was restored, or git cannot fetch or compare the commits.
"""

from collections.abc import Callable
from pathlib         import Path
from pytest          import fixture, mark, param
from subprocess      import CompletedProcess
from tomllib         import loads

ROOT = Path(__file__).resolve().parents[3]


@fixture
def cached_stage(delta: Callable[..., CompletedProcess], tmp_path: Path) -> Path:
    """
    Bakes the upstream formatter's stage before either tree changes.
    """
    stage = tmp_path / "stage"
    baked = delta(
        "rust/bake",
        PROSE_DELTA_BASELINE = str(tmp_path / "upstream"),
        PROSE_DELTA_STAGE    = str(stage)
    )
    assert baked.returncode == 0, baked.stderr
    return stage


def restored(commit: str) -> str:
    """
    Names the cache entry of a stage baked at `commit` under the Python the
    project pins, the key the Delta row hands the task as `RESTORED`.
    """
    tools = loads((ROOT / ".mise/config.toml").read_text(encoding="utf-8"))["tools"]
    return f"corpus-stage-{tools['python']}-{commit}"


def test_rebake_leaves_the_head_a_build_of_its_own(
    delta    : Callable[..., CompletedProcess],
    git      : Callable[..., str],
    tmp_path : Path
):
    """
    Pins that a head formatting a module differently from its parent shows
    that module after the row bakes the parent's stage in place.
    """
    stage    = str(tmp_path / "stage")
    parent   = git(tmp_path / "clone", "rev-parse", "main").strip()
    baked    = delta("gha/baseline", PARENT=parent, STAGE=stage)
    reported = delta("rust/delta", PROSE_DELTA_STAGE=stage)

    assert baked.returncode == reported.returncode == 0
    assert "module.py" in reported.stdout.splitlines()


@mark.parametrize(
    ("edited", "stage", "said"),
    [
        (".mise/lib/browsers.bash", "parent", "serves"),
        (".mise/lib/corpus.bash", "parent", "changes the bake itself"),
        (".mise/lib/delta.bash", "parent", "changes the bake itself"),
        (".mise/tasks/rust/bake", "parent", "changes the bake itself"),
        ("corpus/src/bin/record.rs", "parent", "changes the bake itself"),
        (None, "none", "no stage was restored")
    ]
)
def test_the_row_rebakes_only_a_stage_its_parent_no_longer_matches(
    cached_stage : Path,
    delta        : Callable[..., CompletedProcess],
    edited       : str | None,
    git          : Callable[..., str],
    said         : str,
    stage        : str,
    tmp_path     : Path
):
    """
    Asserts that the row keeps a stage where the head changes a library the
    bake never reads, and that it names the reason wherever it bakes again.
    """
    clone  = tmp_path / "clone"
    parent = git(clone, "rev-parse", "main").strip()
    if edited:
        # The clone's `.mise` links to the checkout's, so only the index takes the edit.
        blob = git(clone, "hash-object", "-w", "--stdin", stdin="true\n").strip()
        git(clone, "update-index", "--add", "--cacheinfo", f"100644,{blob},{edited}")
        git(clone, "commit", "-qm", "edit")

    served = delta(
        "gha/baseline",
        PARENT   = parent,
        RESTORED = restored(parent) if stage == "parent" else "",
        STAGE    = str(cached_stage)
    )

    assert served.returncode == 0, served.stderr
    assert said in served.stdout


@mark.parametrize(
    ("baked", "edited", "said"),
    [
        (None, "README.md", "serves"),
        (None, ".mise/config.toml", "differ in .mise/config.toml"),
        (None, ".mise/lib/corpus.bash", "differ in .mise/lib/corpus.bash"),
        (None, "Cargo.lock", "differ in Cargo.lock"),
        (None, "Cargo.toml", "differ in Cargo.toml"),
        (None, "corpus/Cargo.toml", "differ in corpus/Cargo.toml"),
        (None, "corpus/src/bin/record.rs", "differ in corpus/src/bin/record.rs"),
        (None, "crate/Cargo.toml", "differ in crate/Cargo.toml"),
        (None, "crate/src/formatter", "differ in crate/src/formatter"),
        (None, "unify/Cargo.toml", "differ in unify/Cargo.toml"),
        ("0" * 40, "README.md", "cannot be fetched")
    ]
)
def test_the_row_compares_an_older_stage_with_its_parent(
    baked        : str | None,
    cached_stage : Path,
    delta        : Callable[..., CompletedProcess],
    edited       : str,
    git          : Callable[..., str],
    said         : str,
    tmp_path     : Path
):
    """
    Asserts that the row keeps a stage baked at an earlier commit until a
    file the bake reads differs at the parent, and names why it bakes again.
    """
    clone, upstream = tmp_path / "clone", tmp_path / "upstream"
    earlier         = git(upstream, "rev-parse", "main").strip()
    (upstream / edited).parent.mkdir(exist_ok=True, parents=True)
    with (upstream / edited).open("a", encoding="utf-8") as file:
        file.write("\n")
    git(upstream, "add", edited)
    git(upstream, "commit", "-qm", "edit")
    # The head carries the parent's file, as a pull request merged with its base does.
    blob = git(clone, "hash-object", "-w", str(upstream / edited)).strip()
    git(clone, "update-index", "--add", "--cacheinfo", f"100644,{blob},{edited}")
    git(clone, "commit", "-qm", "merge")

    served = delta(
        "gha/baseline",
        PARENT   = git(upstream, "rev-parse", "main").strip(),
        RESTORED = restored(baked or earlier),
        STAGE    = str(cached_stage)
    )

    assert served.returncode == 0, served.stderr
    assert said in served.stdout


@mark.parametrize(
    ("file", "content", "missing"),
    [
        ("baseline", "", "a nonempty"),
        ("info/exclude", "", "a nonempty"),
        ("pristine", "0" * 40, "the tree named by"),
        ("base-88", "0" * 40, "the tree named by"),
        ("base-88.ndjson", "", "a nonempty"),
        (
            "base-88.ndjson", '{"code":"align-equals","filename":"module.py"}\n',
            "one summary of visited files in"
        ),
        ("base-88.ndjson", '{"code":"align-equals","file', "valid JSON in"),
        ("base-88.ndjson", "null\n", "only JSON objects in"),
        ("base-88.ndjson", "5\n", "only JSON objects in"),
        (
            "base-88.ndjson",
            '{"files_visited":1,"kind":"summary","schema_version":1}\n',
            "whole, nonnegative rule counts in"
        ),
        (
            "base-88.ndjson",
            '{"files_visited":1,"kind":"summary",'
            '"rules_fired":{"align-equals":-1},"schema_version":1}\n',
            "whole, nonnegative rule counts in"
        ),
        (
            "base-88.ndjson",
            '{"files_visited":1,"kind":"summary",'
            '"rules_fired":{"align-equals":null},"schema_version":1}\n',
            "whole, nonnegative rule counts in"
        ),
        (
            "base-88.ndjson",
            '{"files_visited":1,"kind":"summary",'
            '"rules_fired":{"align-equals":1.0},"schema_version":1}\n',
            "whole, nonnegative rule counts in"
        ),
        (
            "base-88.ndjson",
            '{"files_visited":1,"kind":"summary",'
            '"rules_fired":{"align-equals":1e0},"schema_version":1}\n',
            "whole, nonnegative rule counts in"
        ),
        (
            "base-88.ndjson",
            '{"files_visited":"0","kind":"summary",'
            '"rules_fired":{},"schema_version":1}\n',
            "one summary of visited files in"
        ),
        (
            "base-88.ndjson",
            '{"files_visited":1,"kind":"summary",'
            '"rules_fired":{},"schema_version":2}\n',
            "a summary of schema version 1 in"
        ),
        (
            "base-88.ndjson",
            '{"code":"align-equals","filename":null}\n'
            '{"files_visited":1,"kind":"summary",'
            '"rules_fired":{},"schema_version":1}\n',
            "a filename and code per fix in"
        ),
        (
            "base-88.ndjson",
            '{"filename":"module.py"}\n'
            '{"files_visited":1,"kind":"summary",'
            '"rules_fired":{},"schema_version":1}\n',
            "a filename and code per fix in"
        ),
        (
            "base-88.ndjson",
            '{"files_visited":1,"kind":"summary",'
            '"rules_fired":{"align-equals":1},"schema_version":1}\n',
            "a fix per diagnostic its summary counts in"
        )
    ]
)
def test_the_row_rebakes_an_incomplete_cache_hit(
    cached_stage : Path,
    content      : str,
    delta        : Callable[..., CompletedProcess],
    file         : str,
    git          : Callable[..., str],
    missing      : str,
    tmp_path     : Path
):
    """
    Pins that a matching key with an empty file, a record cut off before its
    summary or inside a line, a record holding a bare JSON value, a summary
    of another schema version or whose visit or rule counts are missing or
    malformed, a fix naming no file or no code, a counted fix the record
    leaves out, or a missing tree leads to a fresh stage that the head can
    use, and that the log names which of these the stage held.
    """
    parent = git(tmp_path / "clone", "rev-parse", "main").strip()
    (cached_stage / ".git" / file).write_text(content, encoding="utf-8")
    served = delta(
        "gha/baseline",
        PARENT   = parent,
        RESTORED = restored(parent),
        STAGE    = str(cached_stage)
    )

    assert served.returncode == 0, served.stderr
    assert f"rebaking the baseline at {parent}" in served.stdout
    assert f"the restored stage lacks {missing} {file}" in served.stdout
    reported = delta("rust/delta", PROSE_DELTA_STAGE=str(cached_stage))
    assert reported.returncode == 0, reported.stderr
    assert "module.py" in reported.stdout.splitlines()


@mark.parametrize("file", ["pristine", "base-88"])
def test_the_row_rebakes_a_tree_missing_a_blob(
    cached_stage : Path,
    delta        : Callable[..., CompletedProcess],
    file         : str,
    git          : Callable[..., str],
    tmp_path     : Path
):
    """
    Asserts that a missing blob in either tree triggers a fresh bake at the
    parent before the comparison reads the tree.
    """
    parent = git(tmp_path / "clone", "rev-parse", "main").strip()
    blob   = git(cached_stage, "hash-object", "--stdin", stdin="missing\n").strip()
    tree   = git(
        cached_stage,
        "mktree",
        "--missing",
        stdin = f"100644 blob {blob}\tmodule.py\n"
    )
    (cached_stage / ".git" / file).write_text(tree, encoding="utf-8")
    served = delta(
        "gha/baseline",
        PARENT   = parent,
        RESTORED = restored(parent),
        STAGE    = str(cached_stage)
    )

    assert served.returncode == 0, served.stderr
    assert f"rebaking the baseline at {parent}" in served.stdout
    assert "the restored stage lacks objects referenced by its trees" in served.stdout
    reported = delta("rust/delta", PROSE_DELTA_STAGE=str(cached_stage))
    assert reported.returncode == 0, reported.stderr
    assert "module.py" in reported.stdout.splitlines()


@mark.parametrize(
    "record",
    [
        param(
            (ROOT / "tests/scripts/fixtures/delta/record.ndjson").read_text("utf-8"),
            id = "a refused file"
        ),
        param(
            '{"files_visited":1,"kind":"summary",'
            '"rules_fired":{},"schema_version":1}\n',
            id = "no rule fired"
        )
    ]
)
def test_the_row_serves_a_restored_record_delta_reads(
    cached_stage : Path,
    delta        : Callable[..., CompletedProcess],
    git          : Callable[..., str],
    record       : str,
    tmp_path     : Path
):
    """
    Pins that the row keeps a restored stage, record untouched, where a file
    was refused for its syntax or no rule fired.
    """
    parent = git(tmp_path / "clone", "rev-parse", "main").strip()
    held   = cached_stage / ".git/base-88.ndjson"
    held.write_text(record, encoding="utf-8")
    served = delta(
        "gha/baseline",
        PARENT   = parent,
        RESTORED = restored(parent),
        STAGE    = str(cached_stage)
    )

    assert served.returncode == 0, served.stderr
    assert served.stdout == f"the stage baked at {parent} serves {parent}\n"
    assert held.read_text(encoding="utf-8") == record


@mark.parametrize(
    ("baked", "parent", "said"),
    [
        (None, "side", "side and HEAD cannot be compared"),
        ("side", None, "side and {} cannot be compared")
    ]
)
def test_the_row_rebakes_where_git_cannot_compare_two_commits(
    baked    : str | None,
    delta    : Callable[..., CompletedProcess],
    git      : Callable[..., str],
    parent   : str | None,
    said     : str,
    tmp_path : Path
):
    """
    Asserts that the row bakes again, naming both commits, where comparing
    the pair fails, as it does on a branch the clone holds only as
    `origin/side`.
    """
    upstream = tmp_path / "upstream"
    earlier  = git(upstream, "rev-parse", "main").strip()
    git(upstream, "branch", "side")

    served = delta(
        "gha/baseline",
        PARENT   = parent or earlier,
        RESTORED = restored(baked or earlier),
        STAGE    = str(tmp_path / "stage")
    )

    assert served.returncode == 0, served.stderr
    assert said.format(earlier) in served.stdout
