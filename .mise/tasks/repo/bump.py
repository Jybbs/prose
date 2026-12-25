#!/usr/bin/env -S uv run --script
# MISE alias="bump"
# MISE description="Move the crate to a later version, by part or exactly"
# /// script
# requires-python = ">=3.11"
# dependencies = ["tomlkit==0.15.2"]
# ///
"""
Moves `crate/Cargo.toml` and the `prose` entry of `Cargo.lock` to a later
version, taking the part to raise or the version itself as its one argument.

`patch` raises the last part, `minor` the middle one, and `major` the first,
each zeroing the parts after it, so `0.11.0` moves to `0.11.1`, `0.12.0`, or
`1.0.0`. An exact version is three numbers with no leading zeros, above the
present one. Both files are rewritten through `tomlkit`, which keeps every
other byte as it stood. Any other argument, a present version other than
three dot-separated numbers, or a lockfile whose `prose` entry differs from
the manifest, stops the task before either file is written.
"""

from argparse import ArgumentParser
from pathlib  import Path
from re       import fullmatch
from tomlkit  import parse

EXACT    = r"(?:(?:0|[1-9][0-9]*)\.){2}(?:0|[1-9][0-9]*)"
LOCKFILE = Path("Cargo.lock")
MANIFEST = Path("crate/Cargo.toml")
PARTS    = ("major", "minor", "patch")


def bumped(step: str, version: str) -> str:
    """
    Moves `version` to the release `step` names, either one of its parts
    raised by one with every part after it zeroed, or an exact version.

    Raises:
        SystemExit: `version` is not three numbers, or `step` is neither
                    a part nor a version above it written without leading
                    zeros.
    """
    if not (parts := fullmatch(r"(\d+)\.(\d+)\.(\d+)", version)):
        raise SystemExit(f"{MANIFEST} carries {version}, not three numbers")
    numbers = [int(number) for number in parts.groups()]
    if step in PARTS:
        index = PARTS.index(step)
        zeros = [0] * (len(PARTS) - index - 1)
        return ".".join(map(str, [*numbers[:index], numbers[index] + 1, *zeros]))
    if not fullmatch(EXACT, step):
        raise SystemExit(
            f"{step!r} is not major, minor, patch, or a version such as 1.2.3"
        )
    if [int(number) for number in step.split(".")] <= numbers:
        raise SystemExit(f"{step} is not above {version}, the present version")
    return step


def main():
    """
    Reads the part or version from the command line, then writes the new
    version into the manifest and the lockfile and prints the move.
    """
    parser = ArgumentParser(prog="mise bump", description=__doc__.split("\n\n")[0])
    parser.add_argument("step", metavar="major|minor|patch|X.Y.Z")
    step = parser.parse_args().step

    manifest = parse(MANIFEST.read_text(encoding="utf-8"))
    lockfile = parse(LOCKFILE.read_text(encoding="utf-8"))
    package  = manifest["package"]
    locked   = next(entry for entry in lockfile["package"] if entry["name"] == "prose")
    old      = package["version"]

    if locked["version"] != old:
        raise SystemExit(f"{LOCKFILE} locks prose at {locked['version']}, not {old}")

    package["version"] = locked["version"] = new = bumped(step, old)
    MANIFEST.write_text(manifest.as_string(), encoding="utf-8")
    LOCKFILE.write_text(lockfile.as_string(), encoding="utf-8")
    print(f"prose {old} → {new}")


if __name__ == "__main__":

    main()
