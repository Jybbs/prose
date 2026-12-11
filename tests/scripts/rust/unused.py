"""
Pins the feature comparison `rust:unused` makes across package selections.
"""

from collections.abc import Callable
from pathlib         import Path
from pytest          import MonkeyPatch, fixture
from subprocess      import CompletedProcess, run

ROOT = Path(__file__).resolve().parents[3]


@fixture(autouse=True)
def cargo(stand_in: Callable[..., Path]):
    """
    Puts a stand-in `cargo` first on `PATH` whose `tree` prints a node and
    a `std` feature for `arrayvec` under the whole workspace, and for a
    package selection prints the node alone when `NARROW` is `bare`, or the
    same lines when it is `same`, whose `metadata` lists no package, and
    whose `shear` succeeds.
    """
    stand_in(
        "cargo",
        'case "$1" in\n'
        "  tree)\n"
        '    printf "arrayvec v1\\n"\n'
        '    case "$*" in\n'
        '      *" -p "*) [ "$NARROW" = bare ]'
        " || printf 'arrayvec feature \"std\"\\n' ;;\n"
        "      *) printf 'arrayvec feature \"std\"\\n' ;;\n"
        "    esac ;;\n"
        "  metadata) echo '{\"packages\":[]}' ;;\n"
        "esac\n"
    )


def test_unused_fails_naming_a_dependency_resolving_no_features_in_a_selection(
    monkeypatch: MonkeyPatch
):
    """
    Asserts that a dependency printing a feature under the whole workspace
    and only its node under a package selection fails the task and is named.
    """
    finished = unused(monkeypatch, "bare")

    assert finished.returncode == 1
    assert "  arrayvec" in finished.stderr.splitlines()


def test_unused_passes_where_every_selection_resolves_the_same_features(
    monkeypatch: MonkeyPatch
):
    """
    Asserts that identical feature sets across the selections pass the task.
    """
    assert unused(monkeypatch, "same").returncode == 0


def unused(monkeypatch: MonkeyPatch, narrow: str) -> CompletedProcess[str]:
    """
    Runs `rust:unused` with the stand-in `cargo` narrowing as `narrow`.
    """
    monkeypatch.setenv("NARROW", narrow)
    return run(
        [ROOT / ".mise/tasks/rust/unused"],
        capture_output = True,
        cwd            = ROOT,
        text           = True
    )
