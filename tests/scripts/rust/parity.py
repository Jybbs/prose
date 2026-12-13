"""
Pins the two `cargo` runs of `rust:parity` and the failures it reports.
"""

from collections.abc import Callable
from pathlib         import Path
from pytest          import mark, param
from subprocess      import CompletedProcess, run

TASK = Path(__file__).resolve().parents[3] / ".mise/tasks/rust/parity"


def parity(
    stand_in : Callable[..., Path],
    build    : str
) -> CompletedProcess[str]:
    """
    Runs the task against a stand-in `cargo` that compiles the tests
    silently and runs `build` for the binary build, which receives its
    arguments as `"$*"`.

    Returns:
        The finished run, its output captured as text.
    """
    stand_in(
        "cargo",
        f'[ "$1" = test ] && : > "$(dirname "$0")/tested" && exit\n{build}\n'
    )
    return run([TASK], capture_output=True, text=True)


@mark.parametrize(
    "build, status, message",
    [
        param(
            'echo "   Compiling prose v0.12.0 (/x)" >&2',
            1,
            "Compiling prose v0.12.0",
            id = "library compiled again"
        ),
        param(
            "echo broke >&2; exit 101",
            1,
            "broke",
            id = "build fails"
        ),
        param(
            'echo "   Compiling prose_corpus v0.12.0 (/x)" >&2',
            0,
            "",
            id = "other package compiled"
        )
    ]
)
def test_parity_reports_the_binary_build(
    build    : str,
    message  : str,
    stand_in : Callable[..., Path],
    status   : int
):
    """
    Pins that the task fails on a second compile of the `prose` library and
    on a failed build, and passes where only another package compiles.
    """
    finished = parity(stand_in, build)

    assert finished.returncode == status
    assert message in finished.stderr


def test_parity_builds_the_binary_with_the_unify_package(
    stand_in : Callable[..., Path]
):
    """
    Pins that the binary build selects `prose` and `prose_unify`.
    """
    finished = parity(stand_in, 'echo "   Compiling prose v0 $*" >&2')

    assert "--package prose --package prose_unify" in finished.stderr


def test_parity_builds_the_binaries_after_the_tests(
    stand_in : Callable[..., Path]
):
    """
    Pins that the binary build runs after the test build, where a binary
    build running first compiles the library on a cold target.
    """
    finished = parity(
        stand_in,
        '[ -e "$(dirname "$0")/tested" ] || echo "   Compiling prose v0" >&2'
    )

    assert finished.returncode == 0


def test_parity_compiles_the_workspace_tests_first(
    workspace_task: Callable[..., list[str]]
):
    """
    Pins that the task compiles the workspace's tests, whose one printed
    command is the only one it shows, since it captures the output of the
    binary build that follows.
    """
    assert workspace_task("parity") == [
        "cargo test --exclude prose_wasm --locked --no-run --quiet --workspace"
    ]
