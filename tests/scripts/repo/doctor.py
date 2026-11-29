"""
Pins that each `[doctor.checks]` entry of `.mise/config.toml` that cannot
hold on a CI runner passes there, and fails where its condition does apply.
"""

from collections.abc import Callable
from pathlib         import Path
from pytest          import mark, param
from subprocess      import run
from tomllib         import loads

CHECKS = loads(
    (Path(__file__).resolve().parents[3] / ".mise/config.toml").read_text()
)["doctor"]["checks"]
PATH = "/usr/bin:/bin"


@mark.parametrize(
    ("check", "clone", "env", "code"),
    [
        param("clone", "shallow", {"CI": "true"}, 0, id = "a one-commit clone on CI"),
        param("clone", "shallow", {}, 1, id = "a one-commit clone off CI"),
        param("clone", "full", {}, 0, id = "a full clone off CI"),
        param("token", "full", {"CI": "true"}, 0, id = "no token on CI"),
        param("token", "full", {}, 1, id = "no token off CI"),
        param("venv", "full", {}, 0, id = "no virtualenv loaded")
    ]
)
def test_a_check_passes_only_where_its_condition_applies(
    check    : str,
    clone    : str,
    code     : int,
    env      : dict[str, str],
    scratch  : Callable[[Path], Path],
    stand_in : Callable[..., Path],
    tmp_path : Path
):
    """
    Runs the check in a full or a one-commit clone, beside a `mise` that
    holds no token and names a pinned `python`, so a check whose condition
    applies fails.
    """
    mise = stand_in("mise", 'test "$1" = where && echo /pinned/python\n')
    (origin := tmp_path / "origin").mkdir()
    run(
        ["git", "commit", "-q", "--allow-empty", "-m", "a"],
        check = True,
        cwd   = scratch(origin)
    )
    for name, depth in [("full", []), ("shallow", ["--depth", "1"])]:
        run(
            ["git", "clone", "-q", *depth, origin.as_uri(), name],
            check = True,
            cwd   = tmp_path
        )

    result = run(
        ["sh", "-c", CHECKS[check]["run"]],
        capture_output = True,
        cwd            = tmp_path / clone,
        env            = {"PATH": f"{mise.parent}:{PATH}", **env}
    )
    assert result.returncode == code
