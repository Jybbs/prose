#!/usr/bin/env -S uv run --script
# MISE description="Audit pinned tools and the Python and site lockfiles"
# /// script
# requires-python = ">=3.11"
# ///
"""
Runs uv audit against the locked Python project, then checks for an advisory
against a tool `.mise/config.toml` pins, which `mise audit` looks up in
OSV.dev, or against a package `site/bun.lock` resolves, which `bun audit`
reads from the npm advisory database, whose patched release `gh api` reads
from the GitHub advisory record. A tool from a reader's global mise config
stays out, since each pinned tool is named to `mise audit` as an argument.
A tool `mise audit` lists as unchecked fails too, naming the tool and its
version.

The `AUDIT_IGNORE` variable of `.mise/config.toml` sets advisories aside,
one `<id> <reason>` line each, where the id is an advisory's identifier or
alias, or the name of a tool `mise audit` cannot check. An ignored advisory
passes only while it names no patched release. Once one is named, the task
fails with the entry to delete and the release to lift to.
"""

from collections.abc import Iterator
from dataclasses     import dataclass
from json            import loads
from os              import environ
from pathlib         import Path
from subprocess      import run
from tomllib         import loads as from_toml

CONFIG = Path(".mise/config.toml")


@dataclass(frozen=True)
class Finding:
    """
    Holds one advisory against `subject`, the ids it answers to, and the
    releases it names as patched.
    """

    ids     : tuple[str, ...]
    patched : tuple[str, ...]
    subject : str
    title   : str


def failures(
    findings  : list[Finding],
    ignore    : dict[str, str],
    unchecked : list[str]
) -> Iterator[str]:
    """
    Yields one line for each finding the ignore list leaves out, each
    ignored finding that names a patched release, and each unchecked tool
    the list leaves out.
    """
    for finding in findings:
        entry = next((name for name in finding.ids if name in ignore), None)
        lift  = ", ".join(finding.patched)
        if entry is None:
            tail = f"patched in {lift}" if lift else "no patched release"
            yield (
                f"{finding.ids[0]} against {finding.subject}: "
                f"{finding.title} ({tail})"
            )
        elif lift:
            yield (
                f"delete the AUDIT_IGNORE entry {entry} and lift {finding.subject} "
                f"to {lift}"
            )
    for tool in unchecked:
        if tool.partition("@")[0] not in ignore:
            yield f"{tool} is unchecked by mise audit"


def ignored() -> dict[str, str]:
    """
    Reads the `AUDIT_IGNORE` lines of the config into each id beside its
    reason, stopping on a line that gives no reason.
    """
    config  = from_toml(CONFIG.read_text(encoding="utf-8")).get("vars", {})
    entries = {}
    for line in map(str.strip, config.get("AUDIT_IGNORE", "").splitlines()):
        if line:
            name, _, reason = line.partition(" ")
            if not (reason := reason.strip()):
                raise SystemExit(f"{CONFIG}: AUDIT_IGNORE entry {name} gives no reason")
            entries[name] = reason
    return entries


def main():
    """
    Audits the Python lock, pinned tools and site packages and exits 1 with
    each failure on its own line.
    """
    run(["uv", "audit", "--locked", "--project", "crate"], check=True)
    tools, unchecked = tool_findings(pinned())
    lines            = list(failures(tools + package_findings(), ignored(), unchecked))
    if lines:
        raise SystemExit("\n".join(lines))
    print("No advisory against a pinned tool or a site package")


def output(command: list[str], cwd: str = ".", *, project: bool = False) -> dict:
    """
    Runs `command`, whose exit status reports the advisories it finds, and
    returns the JSON it prints, stopping on output that is not JSON.
    """
    env = environ.copy()
    # A CI job installs a subset but the advisory check covers every pin.
    if project:
        env.pop("MISE_ENABLE_TOOLS", None)
    finished = run(command, capture_output=True, cwd=cwd, env=env, text=True)
    try:
        return loads(finished.stdout)
    except ValueError:
        raise SystemExit(f"{' '.join(command)} failed:\n{finished.stderr}")


def package_findings() -> list[Finding]:
    """
    Returns the advisories `bun audit` reads against `site/bun.lock`, each
    named by its GitHub advisory id.
    """
    return [
        Finding(
            ids     = (advisory := item["url"].rsplit("/", 1)[-1],),
            patched = patched(advisory, package),
            subject = package,
            title   = item["title"]
        )
        for package, items in output(["bun", "audit", "--json"], cwd="site").items()
        for item in items
    ]


def patched(advisory: str, package: str) -> tuple[str, ...]:
    """
    Returns each release the GitHub advisory record names as the first
    patched one for `package`, since a vulnerable-version range names none
    where it ends on a `<=` bound.
    """
    return tuple(
        entry["first_patched_version"]
        for entry in output(["gh", "api", f"/advisories/{advisory}"])["vulnerabilities"]
        if entry["package"]["name"] == package and entry["first_patched_version"]
    )


def pinned() -> list[str]:
    """
    Returns each `tool@version` the project config pins.
    """
    listed = output(["mise", "ls", "--local", "--json"], project=True)
    return [f"{tool}@{entries[0]['version']}" for tool, entries in listed.items()]


def tool_findings(tools: list[str]) -> tuple[list[Finding], list[str]]:
    """
    Looks up `tools` through `mise audit`, returning its advisories and the
    tools it lists as unchecked.
    """
    report = output(["mise", "audit", "--json", *tools], project=True)
    found  = [
        Finding(
            ids     = (item["id"], *item["aliases"]),
            patched = tuple(item["fixed"]),
            subject = f"{item['tool']}@{item['version']}",
            title   = item["summary"]
        )
        for item in report.get("vulnerabilities", [])
    ]
    unchecked = report.get("unchecked", [])
    return found, [f"{item['tool']}@{item['version']}" for item in unchecked]


if __name__ == "__main__":

    main()
