"""
Pins that `site:lint` fails on an `eslint-disable` or `oxlint-disable`
comment under the paths it lints.
"""

from collections.abc import Callable
from pathlib         import Path
from pytest          import fixture, mark, param
from subprocess      import run

TASK = Path(__file__).resolve().parents[3] / ".mise/tasks/site/lint"


@fixture(autouse=True)
def clean_format(stand_in: Callable[..., Path]):
    """
    Requires the site formatting check to use the same settings as the hook.
    """
    stand_in(
        "oxfmt",
        '[ "$*" = "--check --config site/.vitepress/.oxfmtrc.json '
        'site/.vitepress/**/*.{ts,tsx} tests/site/**/*.{ts,tsx}" ]\n'
    )


def test_lint_exits_with_the_status_oxfmt_fails_with(
    stand_in : Callable[..., Path],
    workdir  : Callable[..., Path]
):
    """
    Pins that a formatting failure fails the task even where lint passes.
    """
    stand_in("oxfmt", "exit 4\n")
    stand_in("oxlint", "exit 0\n")
    workdir({"site/.vitepress/clean.ts": "", "tests/site/clean.test.ts": ""})

    assert run([TASK], check=False).returncode == 4


def test_lint_exits_with_the_status_oxlint_fails_with(
    stand_in : Callable[..., Path],
    workdir  : Callable[..., Path]
):
    """
    Pins that the task exits with the status of a failed `oxlint` run.
    """
    stand_in("oxlint", "exit 3\n")
    workdir({"site/.vitepress/clean.ts": "", "tests/site/clean.test.ts": ""})

    assert run([TASK], check=False).returncode == 3


@mark.parametrize(
    "directive",
    [
        "eslint-disable", "eslint-disable-line", "eslint-disable-next-line",
        "oxlint-disable", "oxlint-disable-next-line"
    ]
)
@mark.parametrize(
    "path",
    [
        param("site/.vitepress/lib/a file.ts", id = "site"),
        param("site/.vitepress/lib/.hidden.ts", id = "hidden"),
        param("tests/site/seeded.test.ts", id = "tests")
    ]
)
def test_lint_fails_on_a_disable_comment_and_names_its_file_and_line(
    directive : str,
    path      : str,
    stand_in  : Callable[..., Path],
    workdir   : Callable[..., Path]
):
    """
    Pins that the task exits nonzero once `oxlint` passes, printing the file
    and line of the seeded comment.
    """
    stand_in("oxlint", "exit 0\n")
    workdir(
        {"site/.vitepress/clean.ts": "", "tests/site/clean.test.ts": ""}
        | {path: f"const a = 1\n// {directive} no-undef\nconst b = a\n"}
    )

    finished = run([TASK], capture_output=True, check=False, text=True)

    assert finished.returncode == 1
    assert f"{path}:2:" in finished.stderr


def test_lint_ignores_disable_comments_in_dependencies_and_build_output(
    stand_in : Callable[..., Path],
    workdir  : Callable[..., Path]
):
    """
    Keeps dependencies and generated files outside the source check.
    """
    stand_in("oxlint", "exit 0\n")
    workdir(
        {
            "site/.vitepress/dist/wasm/prose_wasm.d.ts" : "/* eslint-disable */\n",
            "site/.vitepress/node_modules/dep/index.js" : "// oxlint-disable\n",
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
