"""
Pins the version `repo:bump` moves `crate/Cargo.toml` and the `prose` entry
of `Cargo.lock` to for each part and each exact version, that every other
byte of both files stays as it stood, and the inputs it refuses before
writing either file.
"""

from collections.abc import Callable
from pathlib         import Path
from pytest          import MonkeyPatch, fixture, mark, param, raises
from tomllib         import loads as from_toml
from types           import ModuleType

LOCKFILE = """version = 4

[[package]]
name = "other"
version = "{other}"

[[package]]
name = "prose"
version = "{prose}"
dependencies = [
 "other",
]
"""
ROOT     = Path(__file__).resolve().parents[3]
MANIFEST = """[package]
edition                = "2024"
name                   = "prose"
version                = "{prose}"

[package.metadata.ruff]
release = "{other}"
"""


@fixture
def bump(task: Callable[[str], ModuleType]) -> ModuleType:
    """
    Loads the `repo:bump` script.
    """
    return task("repo/bump")


@fixture
def tree(workdir: Callable[[dict[str, str]], Path]) -> Path:
    """
    Writes a working tree whose manifest and lockfile both carry `0.11.0`,
    beside an unrelated `0.11.0` in each, and makes it the current
    directory.
    """
    return workdir(
        {
            "Cargo.lock"       : LOCKFILE.format(other="0.11.0", prose="0.11.0"),
            "crate/Cargo.toml" : MANIFEST.format(other="0.11.0", prose="0.11.0")
        }
    )


@mark.parametrize(
    ("part", "version"),
    [
        param("patch", "0.11.1", id = "patch"),
        param("minor", "0.12.0", id = "minor"),
        param("major", "1.0.0", id = "major"),
        param("0.11.1", "0.11.1", id = "exact patch"),
        param("0.100.0", "0.100.0", id = "exact minor past a shorter number"),
        param("2.0.0", "2.0.0", id = "exact major")
    ]
)
def test_main_moves_the_manifest_and_the_lock_entry(
    bump        : ModuleType,
    monkeypatch : MonkeyPatch,
    part        : str,
    tree        : Path,
    version     : str
):
    """
    Pins that each part raises its own place and zeroes those after it, and
    that an exact version is written as given, in the manifest's
    `[package].version` and the lockfile's `prose` entry alone, keeping the
    manifest's aligned `=` and every other line.
    """
    monkeypatch.setattr("sys.argv", ["bump", part])

    bump.main()

    assert (tree / "crate/Cargo.toml").read_text(encoding="utf-8") == MANIFEST.format(
        other = "0.11.0",
        prose = version
    )
    assert (tree / "Cargo.lock").read_text(encoding="utf-8") == LOCKFILE.format(
        other = "0.11.0",
        prose = version
    )


@mark.parametrize(
    ("files", "message"),
    [
        param(
            {
                "Cargo.lock"       : LOCKFILE.format(
                    other = "0.11.0",
                    prose = "0.11.0-rc.1"
                ),
                "crate/Cargo.toml" : MANIFEST.format(
                    other = "0.11.0",
                    prose = "0.11.0-rc.1"
                )
            },
            "crate/Cargo.toml carries 0.11.0-rc.1, not three numbers",
            id = "prerelease"
        ),
        param(
            {"Cargo.lock": LOCKFILE.format(other="0.11.0", prose="0.10.2")},
            "Cargo.lock locks prose at 0.10.2, not 0.11.0",
            id = "lagging lock"
        )
    ]
)
def test_main_writes_nothing_on_a_refused_input(
    bump        : ModuleType,
    files       : dict[str, str],
    message     : str,
    monkeypatch : MonkeyPatch,
    tree        : Path,
    workdir     : Callable[[dict[str, str]], Path]
):
    """
    Pins that a version other than three numbers, and a lockfile whose
    `prose` entry differs from the manifest, stop the task before it writes
    either file.
    """
    written = {
        path: (tree / path).read_text(encoding="utf-8")
        for path in ("Cargo.lock", "crate/Cargo.toml")
    } | files
    workdir(files)
    monkeypatch.setattr("sys.argv", ["bump", "patch"])

    with raises(SystemExit) as stopped:
        bump.main()

    assert stopped.value.code == message
    assert written == {
        path: (tree / path).read_text(encoding="utf-8") for path in written
    }


@mark.parametrize(
    "argument",
    [
        "0.11.0",
        "0.10.9",
        "0.11.01",
        "00.12.0",
        "v0.12.0",
        "0.12",
        "0.12.0.1",
        "0.12.0-rc.1",
        "0.12.0\n",
        "next",
        ""
    ]
)
def test_main_writes_nothing_on_a_refused_argument(
    argument    : str,
    bump        : ModuleType,
    monkeypatch : MonkeyPatch,
    tree        : Path
):
    """
    Pins that a version at or below the present one, one with a leading
    zero, and a word naming no part each stop the task with a sentence
    before it writes either file.
    """
    written = {
        path: (tree / path).read_text(encoding="utf-8")
        for path in ("Cargo.lock", "crate/Cargo.toml")
    }
    monkeypatch.setattr("sys.argv", ["bump", argument])

    with raises(SystemExit, match="is not"):
        bump.main()

    assert written == {
        path: (tree / path).read_text(encoding="utf-8") for path in written
    }


def test_main_moves_one_line_of_each_tracked_file_to_an_exact_version(
    bump        : ModuleType,
    monkeypatch : MonkeyPatch,
    workdir     : Callable[[dict[str, str]], Path]
):
    """
    Pins that an exact version moves one line of a copy of the tracked
    manifest and one of the tracked lockfile, both lines naming the present
    version and then the asked one.
    """
    tracked = {
        path: (ROOT / path).read_text(encoding="utf-8")
        for path in ("Cargo.lock", "crate/Cargo.toml")
    }
    old = from_toml(tracked["crate/Cargo.toml"])["package"]["version"]
    major, minor, patch = old.split(".")
    new  = f"{major}.{minor}.{int(patch) + 1}"
    tree = workdir(tracked)
    monkeypatch.setattr("sys.argv", ["bump", new])

    bump.main()

    for path, before in tracked.items():
        after = (tree / path).read_text(encoding="utf-8")
        [(left, right)] = [
            (left, right)
            for left, right in zip(before.splitlines(), after.splitlines(), strict=True)
            if left != right
        ]
        assert right == left.replace(f'"{old}"', f'"{new}"')
