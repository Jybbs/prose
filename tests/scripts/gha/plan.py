"""
Checks that the subset matrix reads its family names from structured data,
and pins which pull requests `gha:plan` builds wheels on.
"""

from collections.abc   import Callable
from pathlib           import Path
from pytest            import MonkeyPatch, mark, param
from pytest_subprocess import FakeProcess
from types             import ModuleType

CONFIG = """
min_version = "1"
[env]
FLAGS = "a"
[tasks.lint]
run = "a"
[tools]
bun  = "1"
rust = { version = "1", profile = "minimal" }
uv   = "1"
"""

LOCK = """
[[tools.bun]]
version = "1"
[[tools.rust]]
version = "1"
[[tools.uv]]
version = "1"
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
        param([".mise/config.toml"], 'bun  = "1"', 'bun  = "2"', False, id = "bun"),
        param([".mise/config.toml"], 'uv   = "1"', 'uv   = "2"', True, id = "uv"),
        param([".mise/config.toml"], '"minimal"', '"default"', True, id = "profile"),
        param([".mise/config.toml"], 'FLAGS = "a"', 'FLAGS = "b"', True, id = "env"),
        param([".mise/config.toml"], 'run = "a"', 'run = "b"', False, id = "task"),
        param(
            [".mise/mise.lock"],
            '[[tools.bun]]\nversion = "1"',
            '[[tools.bun]]\nversion = "2"',
            False,
            id = "bun locked"
        ),
        param(
            [".mise/mise.lock"],
            '[[tools.rust]]\nversion = "1"',
            '[[tools.rust]]\nversion = "2"',
            True,
            id = "rust locked"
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
