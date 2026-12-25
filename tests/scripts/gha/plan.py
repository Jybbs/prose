"""
Checks that the subset matrix reads its family names from structured data,
and pins which pull requests `gha:plan` builds wheels on and the lines a
wheel plan emits.
"""

from collections.abc   import Callable
from pathlib           import Path
from pytest            import CaptureFixture, MonkeyPatch, mark, param
from pytest_subprocess import FakeProcess
from types             import ModuleType

CONFIG = """
min_version = "1"
[env]
FLAGS = "a"
[settings]
jobs = 1
[tasks.lint]
run = "a"
[tool_config]
locked = true
[tools]
bun          = "1"
maturin      = "1"
mr-boxington = "1"
python       = "1"
rust         = { version = "1", profile = "minimal" }
uv           = "1"
"""

LOCK = """
[[tools.bun]]
version = "1"
[[tools.maturin]]
version = "1"
[[tools.mr-boxington]]
version = "1"
[[tools.python]]
version = "1"
[[tools.rust]]
version = "1"
[[tools.uv]]
version = "1"
"""

PLATFORMS = """
[[platforms]]
label   = "Linux"
name    = "linux"
pattern = "*linux*.whl"
runner  = "ubuntu"
smoke   = true
[[platforms]]
label   = "Source"
name    = "sdist"
pattern = "*.tar.gz"
"""

RELEASE = """
on:
  pull_request:
    paths: [.mise/config.toml, .mise/mise.lock, Cargo.lock, vendor/**]
"""


@mark.parametrize(
    ("changed", "old", "new", "expected"),
    [
        param(["Cargo.lock"], "", "", True, id = "crate lockfile"),
        param(["vendor/patched/src/lib.rs"], "", "", True, id = "vendored source"),
        param(["Cargo.lock", ".mise/config.toml"], "", "", True, id = "beside pins"),
        *(
            param(
                [".mise/config.toml"],
                f'{tool:12} = "1"',
                f'{tool:12} = "2"',
                tool != "bun",
                id = tool
            )
            for tool in ("bun", "maturin", "mr-boxington", "python", "uv")
        ),
        param([".mise/config.toml"], '"minimal"', '"default"', True, id = "profile"),
        param([".mise/config.toml"], 'FLAGS = "a"', 'FLAGS = "b"', True, id = "env"),
        param([".mise/config.toml"], 'min_version = "1"', "", True, id = "floor"),
        param([".mise/config.toml"], "jobs = 1", "jobs = 2", True, id = "setting"),
        param([".mise/config.toml"], "locked = true", "", True, id = "tool_config"),
        param([".mise/config.toml"], 'run = "a"', 'run = "b"', False, id = "task"),
        *(
            param(
                [".mise/mise.lock"],
                f'[[tools.{tool}]]\nversion = "1"',
                f'[[tools.{tool}]]\nversion = "2"',
                tool != "bun",
                id = f"{tool} locked"
            )
            for tool in ("bun", "maturin", "mr-boxington", "python", "rust", "uv")
        ),
        param([".github/README.md", "crate/src/lib.rs"], "", "", False, id = "other")
    ]
)
def test_a_pull_request_builds_wheels_only_where_it_reaches_one(
    changed     : list[str],
    expected    : bool,
    fp          : FakeProcess,
    monkeypatch : MonkeyPatch,
    new         : str,
    old         : str,
    task        : Callable[[str], ModuleType],
    workdir     : Callable[..., Path]
):
    """
    Pins that a pull request builds wheels for a change to a file the
    release trigger selects, and for a change to the mise config or lockfile
    only where it reaches a pin, a setting, or a variable a wheel build
    reads.
    """
    workdir({".github/workflows/release.yml": RELEASE})
    plan = task("gha/plan")
    monkeypatch.setattr(plan, "changed", lambda: changed)
    monkeypatch.setenv("GITHUB_EVENT_NAME", "pull_request")
    monkeypatch.setenv("PARENT", "base")
    for name, text in ((".mise/config.toml", CONFIG), (".mise/mise.lock", LOCK)):
        fp.register(["git", "show", f"base:{name}"], stdout=text)
        fp.register(
            ["git", "show", f"HEAD:{name}"],
            stdout = text.replace(old, new) if old else text
        )

    assert plan.alters_wheels() is expected


@mark.parametrize(("built", "line"), [(False, "wheels=false"), (True, "wheels=true")])
def test_a_wheel_plan_emits_its_matrix_its_smoke_wheel_and_its_verdict(
    built       : bool,
    capsys      : CaptureFixture[str],
    line        : str,
    monkeypatch : MonkeyPatch,
    task        : Callable[[str], ModuleType],
    workdir     : Callable[..., Path]
):
    """
    Pins that the wheel plan emits a row for each platform carrying a
    runner, holding the fields a matrix row reads, then the wheel the smoke
    test installs and whether the run builds any.
    """
    workdir({".github/scripts/platforms.toml": PLATFORMS})
    plan = task("gha/plan")
    monkeypatch.setattr(plan, "alters_wheels", lambda: built)
    for name in ("GITHUB_OUTPUT", "GITHUB_REF_TYPE"):
        monkeypatch.delenv(name, raising=False)

    plan.wheels()

    assert capsys.readouterr().out.splitlines() == [
        'matrix={"include": [{"name": "linux", "runner": "ubuntu"}]}',
        "smoke=wheels-linux",
        line
    ]


@mark.parametrize("event", ["push", "workflow_dispatch"])
def test_every_event_but_a_pull_request_builds_wheels(
    event       : str,
    monkeypatch : MonkeyPatch,
    task        : Callable[[str], ModuleType]
):
    """
    Pins that a tag push and a manual run build wheels without reading
    a change.
    """
    monkeypatch.setenv("GITHUB_EVENT_NAME", event)

    assert task("gha/plan").alters_wheels()


def test_badges_read_family_metadata(
    task    : Callable[[str], ModuleType],
    workdir : Callable[..., Path]
):
    """
    A family slug can contain a hyphen and its fields can arrive in any
    order.
    """
    workdir(
        {
            "site/.vitepress/lib/shared/families.json":
                '{"new-family":{"label":"New family","warmth":"warm","badge":"🪜"}}'
        }
    )
    assert task("gha/plan").badges() == {"new-family": ("🪜", "New family")}
