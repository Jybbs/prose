"""
Pins that the baseline `gha:baseline` bakes in place and the head
`rust:delta` then formats with each come from a build of their own.
"""

from collections.abc import Callable
from functools       import partial
from pathlib         import Path
from pytest          import mark
from subprocess      import CompletedProcess, run


def test_rebake_leaves_the_head_a_build_of_its_own(
    delta    : Callable[..., CompletedProcess],
    tmp_path : Path
):
    """
    Pins that a head formatting a module differently from its parent shows
    that module after the row bakes the parent's stage in place.
    """
    stage  = str(tmp_path / "stage")
    parent = run(
        ["git", "rev-parse", "main"],
        capture_output = True,
        check          = True,
        cwd            = tmp_path / "clone",
        text           = True
    ).stdout.strip()
    baked    = delta("gha/baseline", PARENT=parent, STAGE=stage)
    reported = delta("rust/delta", PROSE_DELTA_STAGE=stage)

    assert baked.returncode == reported.returncode == 0
    assert "module.py" in reported.stdout.splitlines()


@mark.parametrize(
    ("edited", "stage", "said"),
    [
        (".mise/lib/browsers.bash", "parent", "serves"),
        (".mise/lib/corpus.bash", "parent", "changes the bake itself"),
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
    git = partial(
        run,
        capture_output = True,
        check          = True,
        cwd            = tmp_path / "clone",
        text           = True
    )
    parent = git(["git", "rev-parse", "main"]).stdout.strip()
    if edited:
        # The clone's `.mise` links to the checkout's, so only the index takes the edit.
        blob  = git(["git", "hash-object", "-w", "--stdin"], input="true\n")
        entry = f"100644,{blob.stdout.strip()},{edited}"
        git(["git", "update-index", "--add", "--cacheinfo", entry])
        git(["git", "commit", "-qm", "edit"])

    served = delta(
        "gha/baseline",
        PARENT   = parent,
        RESTORED = f"corpus-stage-3.15.3-{parent}" if stage == "parent" else "",
        STAGE    = str(tmp_path / "stage")
    )

    assert served.returncode == 0, served.stderr
    assert said in served.stdout
