"""
Checks that a missing link or a cold mise cache does not reinstall packages.
"""

from collections.abc import Callable
from pathlib         import Path
from subprocess      import run

TASK = Path(__file__).resolve().parents[3] / ".mise/tasks/site/bake"


def test_bake_reuses_only_an_intact_install(
    stand_in : Callable[..., Path],
    workdir  : Callable[..., Path]
):
    """
    A patch edit and a missing executable both invalidate the install.
    """
    stand_in(
        "bun",
        'if [ "$1" = --version ]; then echo 1.4.4; exit; fi\n'
        'echo "$*" >> installs\n'
        "mkdir -p node_modules/.bin\n"
        "touch node_modules/.bin/vitest\n"
        "chmod +x node_modules/.bin/vitest\n"
    )
    site = workdir(
        {
            ".vitepress/patches/one.patch": "one",
            "bun.lock"     : "locked",
            "bunfig.toml"  : "",
            "package.json" : "{}"
        },
        root = "site"
    )
    tests = site.parent / "tests"
    tests.mkdir()
    run([TASK], check=True)
    (tests / "node_modules").rename(tests / "old")
    run([TASK], check=True)
    assert (tests / "node_modules").resolve() == site / "node_modules"
    (site / ".vitepress/patches/one.patch").write_text("two")
    run([TASK], check=True)
    (site / "node_modules/.bin/vitest").rename(site / "old")
    run([TASK], check=True)
    assert (site / "installs").read_text().splitlines() == [
        "install --frozen-lockfile --ignore-scripts"
    ] * 3
