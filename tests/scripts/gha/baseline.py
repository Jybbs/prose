"""
Pins that the baseline `gha:baseline` bakes in place and the head
`rust:delta` then formats with each come from a build of their own.
"""

from collections.abc import Callable
from pathlib         import Path
from pytest          import mark
from subprocess      import CompletedProcess, run


def git(root: Path, *args: str, stdin: str | None = None) -> str:
    """
    Runs `git` with `args` in `root`, raising where the command fails.

    Returns:
        What the command printed, stripped.
    """
    return run(
        ["git", *args],
        capture_output = True,
        check          = True,
        cwd            = root,
        input          = stdin,
        text           = True
    ).stdout.strip()


def test_rebake_leaves_the_head_a_build_of_its_own(
    delta    : Callable[..., CompletedProcess],
    tmp_path : Path
):
    """
    Pins that a head formatting a module differently from its parent shows
    that module after the row bakes the parent's stage in place.
    """
    stage    = str(tmp_path / "stage")
    parent   = git(tmp_path / "clone", "rev-parse", "main")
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
        (None, "none", "no stage was restored")
    ]
)
def test_the_row_rebakes_only_a_stage_its_parent_no_longer_matches(
    delta    : Callable[..., CompletedProcess],
    edited   : str | None,
    said     : str,
    stage    : str,
    tmp_path : Path
):
    """
    Asserts that the row keeps a stage where the head changes a library the
    bake never reads, and that it names the reason wherever it bakes again.
    """
    clone  = tmp_path / "clone"
    parent = git(clone, "rev-parse", "main")
    if edited:
        # The clone's `.mise` links to the checkout's, so only the index takes the edit.
        blob = git(clone, "hash-object", "-w", "--stdin", stdin="true\n")
        git(clone, "update-index", "--add", "--cacheinfo", f"100644,{blob},{edited}")
        git(clone, "commit", "-qm", "edit")

    served = delta(
        "gha/baseline",
        PARENT   = parent,
        RESTORED = f"corpus-stage-3.15.3-{parent}" if stage == "parent" else "",
        STAGE    = str(tmp_path / "stage")
    )

    assert served.returncode == 0, served.stderr
    assert said in served.stdout


@mark.parametrize(
    ("baked", "edited", "said"),
    [
        (None, "README.md", "serves"),
        (None, "crate/src/formatter", "differ in crate/src/formatter"),
        ("0" * 40, "README.md", "cannot be fetched")
    ]
)
def test_the_row_compares_an_older_stage_with_its_parent(
    baked    : str | None,
    delta    : Callable[..., CompletedProcess],
    edited   : str,
    said     : str,
    tmp_path : Path
):
    """
    Asserts that the row keeps a stage baked at an earlier commit until a
    file the bake reads differs at the parent, and names why it bakes again.
    """
    upstream = tmp_path / "upstream"
    earlier  = git(upstream, "rev-parse", "main")
    with (upstream / edited).open("a", encoding="utf-8") as file:
        file.write("\n")
    git(upstream, "add", edited)
    git(upstream, "commit", "-qm", "edit")

    served = delta(
        "gha/baseline",
        PARENT   = git(upstream, "rev-parse", "main"),
        RESTORED = f"corpus-stage-3.15.3-{baked or earlier}",
        STAGE    = str(tmp_path / "stage")
    )

    assert served.returncode == 0, served.stderr
    assert said in served.stdout
