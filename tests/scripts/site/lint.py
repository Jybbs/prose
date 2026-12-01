"""
Pins that `site:lint` fails on an `oxlint-disable` comment under the paths
it lints.
"""

from collections.abc import Callable
from pathlib         import Path
from pytest          import mark, param
from subprocess      import run

TASK = Path(__file__).resolve().parents[3] / ".mise/tasks/site/lint"


def test_lint_exits_with_the_status_oxlint_fails_with(
    stand_in : Callable[..., Path],
    workdir  : Callable[..., Path]
):
    """
    Pins that the task stops on `oxlint`'s own failure, before it searches
    for a disable comment.
    """
    stand_in("oxlint", "exit 3\n")
    workdir({"site/.vitepress/clean.ts": "", "tests/site/clean.test.ts": ""})

    assert run([TASK], check=False).returncode == 3


@mark.parametrize(
    "path",
    [
        param("site/.vitepress/lib/seeded.ts", id = "site"),
        param("tests/site/seeded.test.ts", id = "tests")
    ]
)
def test_lint_fails_on_a_disable_comment_and_names_its_file_and_line(
    path     : str,
    stand_in : Callable[..., Path],
    workdir  : Callable[..., Path]
):
    """
    Pins that the task exits nonzero once `oxlint` passes, printing the file
    and line of the seeded comment.
    """
    stand_in("oxlint", "exit 0\n")
    workdir(
        {"site/.vitepress/clean.ts": "", "tests/site/clean.test.ts": ""}
        | {path: "const a = 1\n// oxlint-disable-next-line no-undef\nconst b = a\n"}
    )

    finished = run([TASK], capture_output=True, check=False, text=True)

    assert finished.returncode == 1
    assert f"{path}:2:" in finished.stderr


def test_lint_ignores_a_disable_comment_under_node_modules(
    stand_in : Callable[..., Path],
    workdir  : Callable[..., Path]
):
    """
    Pins that the task exits zero where the only disable comment stands in a
    dependency folder.
    """
    stand_in("oxlint", "exit 0\n")
    workdir(
        {
            "site/.vitepress/node_modules/dep/index.js": "// oxlint-disable\n",
            "tests/site/clean.test.ts": ""
        }
    )

    assert run([TASK], check=False).returncode == 0


def test_lint_passes_where_no_disable_comment_stands(
    stand_in : Callable[..., Path],
    workdir  : Callable[..., Path]
):
    """
    Pins that the task exits zero once `oxlint` passes and no file under its
    paths holds a disable comment.
    """
    stand_in("oxlint", "exit 0\n")
    workdir(
        {
            "site/.vitepress/lib/clean.ts" : "const a = 1\n",
            "tests/site/clean.test.ts"     : ""
        }
    )

    assert run([TASK], check=False).returncode == 0
