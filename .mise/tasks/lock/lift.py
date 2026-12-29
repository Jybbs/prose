#!/usr/bin/env -S uv run --script
# MISE alias="lift"
# MISE description="List, try, and write every outdated pin"
# /// script
# requires-python = ">=3.11"
# dependencies = ["packaging==26.4", "tomlkit==0.15.3"]
# ///
"""
Lists every pin behind its newest release as one Markdown table, then
tries the lifts in a scratch clone under `--try` and writes them under
`--write`. A second table lists each newer release a cooldown holds back,
under mise's `minimum_release_age`, Cargo's `global-min-publish-age`, Bun's
`minimumReleaseAge`, uv's `exclude-newer`, or `pinact`'s `--min-age`, beside
the time each clears.

A pin is read from each home it is written in. Pins sharing a name, which
covers every set `repo:audit` holds equal, take one row and move together,
and so do the `ruff_*` crates with the `ruff` tool and the release
`[package.metadata.ruff]` names. The reports of mise, Cargo, uv, and bun
give the newest release of the pins they cover, and a registry gives it for
every other pin. A release any of these cooldowns holds back stays out of
the newest release a row lifts to, so no row or write takes one until it
clears. For a tool with separate platform declarations, the newest common
release must clear every backend's window. The held table gives the last
clearance time, or leaves it blank if any date is unknown.

`--try` lifts every pin in a scratch clone carrying the checkout's
uncommitted and untracked files and runs `mise ci` there, logging each
attempt under `.cache/lift/`. Where that attempt fails and a major lift is
left to hold back, it tries again with every major lift held back, which
is one retry for a lone major lift, and that lift stays held back where the
retry passes. A failure that remains, or a first failure with no major lift
left to hold back, ends the trial with a report that the failure remains
with every major lift held back. Where holding back two or more major lifts
passes, it retries with each one held back in turn and stops at the first
that passes, keeping every major lift held back where none does. `--write`
moves tools through `mise upgrade --bump`, each site package through `bun
update --latest`, and each action not written through a YAML anchor through
`pinact`, each under its own release window. Where a split tool needs an
earlier common release, the write pins it directly on every platform. It
writes the remaining pins, locks and installs the lifted tools, moves each
lifted package in its manager's lockfile, and runs `mise relock`, taking the
holds the trial settles on when `--try` is given too. `--hold <pin>` leaves
a pin where it stands, and a name the table omits exits 2 before any trial
or write.
"""

from argparse           import ArgumentParser
from collections        import defaultdict
from collections.abc    import Iterable, Iterator
from concurrent.futures import ThreadPoolExecutor
from dataclasses        import dataclass, field, replace
from datetime           import UTC, datetime, timedelta
from functools          import cache, partial, reduce
from gzip               import decompress
from io                 import BytesIO
from itertools          import chain
from json               import loads as from_json
from operator           import getitem
from os                 import environ, pathsep
from packaging.requirements import Requirement
from packaging.utils        import canonicalize_name
from packaging.version      import InvalidVersion, Version
from pathlib                import Path
from re             import escape, finditer, fullmatch, search, sub
from shlex          import join
from shutil         import copy2, rmtree
from subprocess     import PIPE, STDOUT, run
from sys            import stderr
from tarfile        import open as open_tar
from tempfile       import TemporaryDirectory
from tomlkit        import parse
from tomllib        import loads as from_toml
from typing         import TextIO
from urllib.parse   import quote
from urllib.request import Request, urlopen

AGENT        = "prose lock:lift (https://github.com/Jybbs/prose)"
CARGO_REPORT = ("cargo", "update", "--dry-run", "--verbose")
CONFIG       = ".mise/config.toml"
COVERED      = {"bun", "cargo", "mise", "uv"}
CRATES       = "https://index.crates.io"
DEPENDENCIES = [
    ("workspace", "dependencies"),
    ("build-dependencies",),
    ("dependencies",),
    ("dev-dependencies",)
]
ECOSYSTEMS = {
    "action" : "actions",
    "bun"    : "npm",
    "cargo"  : "rust",
    "npm"    : "npm",
    "pypi"   : "pip",
    "uv"     : "pip"
}
INPUTS = {"maturin-version": ("maturin", ""), "wranglerVersion": ("wrangler", "npm")}
LOGS   = Path(".cache/lift")
PINACT = 3
PYPI   = "https://pypi.org/pypi"
RUFF   = "ruff"
SCRIPT_BLOCK = r"(?m)^# /// script$\s(?P<content>(?:^#(?:| .*)$\s)+)^# ///$"
SPANS        = ("days", "hours", "minutes", "seconds", "weeks")
USES         = (
    r"uses\s*:\s*(?P<anchor>&[\w-]+\s+)?(?P<repo>[\w.-]+/[\w.-]+)(?:/[\w./-]*)?"
    r"@(?P<written>[0-9a-f]{40})\b"
)


@dataclass(frozen=True)
class Home:
    """
    Holds one place a pin is written, as a file beside the keys `tomlkit`
    reaches the pin by in TOML, or a pattern whose every match holds the pin
    in any other file. `parts` counts the components of the version the home
    writes, where zero writes them all.
    """

    path    : str
    keys    : tuple[str, ...] = ()
    parts   : int             = 0
    pattern : str             = ""

    def rewrite(self, new: str, old: str, text: str) -> str:
        """
        Moves the pin this home holds in `text` from `old` to `new`, keeping
        any operator ahead of the version and every other byte as it stood.
        """
        if not self.keys:
            bounded = rf"(?<![\d.]){escape(old)}(?![\d.])"
            return sub(self.pattern, lambda match: sub(bounded, new, match[0]), text)

        document     = parse(text)
        *tables, key = self.keys
        table        = reduce(getitem, tables, document)
        if isinstance(table[key], dict):
            table, key = table[key], "version"
        table[key] = table[key].removesuffix(old) + new
        return document.as_string()

    def shown(self, version: str) -> str:
        """
        Formats `version` as this home writes it, without build metadata and
        cut to its first `parts` components where `parts` is set.
        """
        plain = version.partition("+")[0]
        return ".".join(plain.split(".")[: self.parts]) if self.parts else plain


@dataclass(frozen=True)
class Pin:
    """
    Holds one pinned version as its home writes it, the row it is listed
    under, the package its source knows it by, and that source. A source is
    a manager whose report covers the pin (`bun`, `cargo`, `mise`, `uv`), a
    registry read for the pin alone (`action`, `npm`, `pypi`), or empty for
    a home that follows the rest of its row. A pin the lockfile alone holds
    carries no home. An action whose `uses` line carries a YAML anchor is
    marked, since `pinact` leaves it unchanged.
    """

    home     : Home | None
    name     : str
    package  : str
    source   : str
    written  : str
    anchored : bool = False

    @property
    def covered(self) -> bool:
        """
        Checks whether a manager's report covers this pin.
        """
        return self.source in COVERED

    @property
    def ecosystem(self) -> str | None:
        """
        Names the ecosystem a Dependabot alert files this pin's package
        under, giving `None` for a source Dependabot does not read.
        """
        return ECOSYSTEMS.get(self.source)

    @property
    def minimum_age(self) -> str:
        """
        Reads the tool's own release cutoff or the shared mise setting.
        """
        option = ("tools", self.package, "minimum_release_age")
        return nested(option, toml(CONFIG)) or cutoff()

    @property
    def reported(self) -> tuple[str, str, str]:
        """
        Keys this pin as a manager's report lists it, by its source, its
        package's canonical name, and its written version.
        """
        return self.source, canonicalize_name(self.package), self.written

    @property
    def script(self) -> str | None:
        """
        Names the task script whose PEP 723 block holds this pin, giving
        `None` where another home or the lockfile alone holds it.
        """
        return self.home.path if self.home and self.home.path.endswith(".py") else None

    @property
    def upgraded(self) -> bool:
        """
        Checks whether a command writes this pin, which is `mise upgrade
        --bump` for every mise tool but the `ruff` tool that moves with its
        crates, and `pinact` for every action whose `uses` line carries no
        YAML anchor, which it leaves unchanged.
        """
        return (
            self.source == "mise" and self.name != RUFF
            or self.source == "action" and not self.anchored
        )

    @property
    def windowed(self) -> str:
        """
        Names the manager whose release window applies to this pin, which is
        `bun` for an `overrides` entry in the docs site's manifest and the
        pin's own source for any other pin.
        """
        if self.source == "npm" and self.home and self.home.path == "site/package.json":
            return "bun"
        return self.source

    @classmethod
    def from_requirement(cls, path: str, requirement: str, source: str) -> "Pin | None":
        """
        Reads the pin a Python `requirement` written in the file at `path`
        holds, giving `None` where no `==` specifier pins it to one release.
        """
        parsed  = Requirement(requirement)
        version = next(
            (spec.version for spec in parsed.specifier if spec.operator == "=="),
            None
        )
        if version is None:
            return None
        return cls(
            home    = Home(path, pattern=rf'"{escape(parsed.name)}(?![\w.-])[^"]*"'),
            name    = canonicalize_name(parsed.name),
            package = parsed.name,
            source  = source,
            written = version
        )

    def held(self, reports: "Reports") -> list["Held"]:
        """
        Lists each release a cooldown holds back from this pin, beside the
        time it clears. A crate's is the release Cargo's report names under
        `global-min-publish-age`, a tool's is each release newer than the
        one mise's report gives under `minimum_release_age`, an action's
        is each release younger than `pinact`'s window above the newest
        one that has cleared it, and a docs-site or crate package's is
        each release newer than its manager's report that is still younger
        than the window `window` reads. A prerelease counts only for a pin
        standing on one.
        """
        if self.source == "cargo":
            if not (version := reports.withheld.get(self.reported)):
                return []
            return [Held(
                self.released(version).cleared(publish_age()),
                self.name,
                version
            )]
        if self.source == "action":
            age   = f"{PINACT} days"
            now   = datetime.now(UTC)
            floor = release(self.package)
            return [
                Held(each.cleared(age), self.name, each.version)
                for each in published(self.package)
                if (each.cleared(age) or now) > now
                if not floor or ordered(each.version) > ordered(floor.version)
            ]
        if (
            self.windowed not in {"bun", "mise", "uv"}
            or (self.source == "uv" and self.script)
        ):
            return []

        floor = ordered(reports.newest(self))
        newer = [
            release for release in self.releases()
            if (version := ordered(release.version)) > floor
            if not version.is_prerelease or ordered(self.written).is_prerelease
        ]
        if not newer:
            return []
        if self.source == "mise":
            age = self.minimum_age
        else:
            age   = window(self.windowed)
            now   = datetime.now(UTC)
            newer = [each for each in newer if (each.cleared(age) or now) > now]
        return [Held(
            release.cleared(age),
            self.name,
            release.version
        ) for release in newer]

    def released(self, version: str | None = None) -> "Release":
        """
        Looks up the release of this pin's package at `version`, or its
        newest release where no version is given, beside when its registry
        says it was published, where a docs-site package without a version
        is its newest stable release its window has cleared. A tool's time
        is the `created_at` mise lists for it, a crate's comes from the
        `pubtime` the crates.io sparse index serves, an npm package's from
        its registry's `time` map, and a Python package's from the earliest
        file PyPI lists.
        """
        if self.source == "mise":
            found = (each for each in self.releases() if each.version == version)
            return next(found, Release(version))
        if self.source == "cargo":
            lines = downloaded(index(self.package)).decode().splitlines()
            found = (from_json(line) for line in lines)
            entry = next(each for each in found if each["vers"] == version)
            return Release(version, stamp(entry.get("pubtime")))
        if self.source in {"bun", "npm"}:
            document = packument(self.package)
            now      = datetime.now(UTC)
            version  = version or (
                max(
                    (
                        each.version for each in self.releases()
                        if not ordered(each.version).is_prerelease
                        if (each.cleared(window("bun")) or now) <= now
                    ),
                    key = ordered
                )
                if self.windowed == "bun"
                else document["dist-tags"]["latest"]
            )
            return Release(version, stamp(document["time"].get(version)))
        document = fetched(
            url = "/".join(filter(None, [PYPI, self.package, version, "json"]))
        )
        files = [file["upload_time_iso_8601"] for file in document["urls"]]
        return Release(document["info"]["version"], stamp(min(files, default=None)))

    @cache
    def releases(self) -> list["Release"]:
        """
        Reads every release of this package beside when it was published,
        from the registry for a `bun` or `uv` pin, and for a tool from the
        `created_at` mise lists, read with the `minimum_release_age` cutoff
        off so the releases it holds back are listed too.
        """
        if self.source in {"bun", "npm"}:
            document = packument(self.package)
            return [
                Release(version, stamp(document["time"].get(version)))
                for version in document["versions"]
            ]
        if self.source == "uv":
            listed = fetched(f"{PYPI}/{self.package}/json")["releases"]
            return [
                Release(
                    version,
                    stamp(
                        text = min(
                            (file["upload_time_iso_8601"] for file in files),
                            default = None
                        )
                    )
                )
                for version, files in listed.items()
            ]
        listed = output(
            "mise",
            "ls-remote",
            "--json",
            "--minimum-release-age",
            "0s",
            self.package
        )
        return [
            Release(each["version"], stamp(each.get("created_at")))
            for each in from_json(listed)
        ]


@dataclass(frozen=True)
class Release:
    """
    Holds a release's version beside the time it was published, which a
    registry may leave unreported.
    """

    version   : str
    published : datetime | None = None

    def cleared(self, age: str) -> datetime | None:
        """
        Computes when a cooldown of `age` stops holding this release back,
        giving `None` where the release reports no time or `age` is no count
        of seconds, minutes, hours, days, or weeks. A count takes the unit's
        initial, as mise writes `24h`, or its name, as Cargo writes `24
        hours`, so a date, a span of months, or a compound span like `1h30m`
        clears at no known time.
        """
        span = fullmatch(r"(\d+) ?([a-z]+)", age)
        unit = span and next(
            (name for name in SPANS if span[2] in {name, name[0], name[:-1]}),
            None
        )
        if self.published is None or not unit:
            return None
        return self.published + timedelta(**{unit: int(span[1])})


@dataclass(frozen=True)
class Held:
    """
    Holds a release a cooldown keeps out of its manager's report, beside the
    row it belongs to and when the cooldown clears it.
    """

    clears  : datetime | None
    name    : str
    version : str

    def cells(self) -> list[str]:
        """
        Lays this release out as the cells of the held table, in its column
        order.
        """
        cleared = f"{self.clears:%Y-%m-%d %H:%M} UTC" if self.clears else ""
        return [f"`{self.name}`", f"`{self.version}`", cleared]


@dataclass(frozen=True)
class Reports:
    """
    Holds the newest release each manager's report gives for the packages it
    covers, keyed by the manager, the package, and the version it resolves
    today, beside each newer crate release Cargo's report names as held
    back by `global-min-publish-age`. A package a report omits stands at its
    newest release.
    """

    releases : dict[tuple[str, str, str], str]
    withheld : dict[tuple[str, str, str], str] = field(default_factory=dict)

    def newest(self, pin: Pin) -> str:
        """
        Reads the newest release the report covering `pin` gives, which
        is its written version where the report omits it. A docs-site pin
        standing on a prerelease takes the highest PEP 440 version its
        registry lists that the `minimumReleaseAge` window has cleared,
        because `bun outdated` reads only the `latest` dist-tag.
        """
        if pin.source == "bun" and ordered(pin.written).is_prerelease:
            now = datetime.now(UTC)
            return max(
                (
                    each.version for each in pin.releases()
                    if (each.cleared(window("bun")) or now) <= now
                ),
                key = ordered
            )
        return self.releases.get(pin.reported, pin.written)

    @classmethod
    def read(cls, scripts: list[str]) -> "Reports":
        """
        Runs `bun outdated`, `cargo update --dry-run`, `mise outdated`, and
        `uv tree --outdated` side by side, the last over the project and
        each of `scripts`, and reads the reports they print. Cargo's run
        resolves the whole lockfile, which refreshes the registry index,
        lists a crate whose newest release needs a newer Rust beside that
        requirement, and lists a crate whose newest release is younger than
        `global-min-publish-age` beside the time it was published, leaving
        that crate at the release it resolves to under the cooldown.
        """
        with ThreadPoolExecutor() as pool:
            bun   = pool.submit(output, "bun", "outdated", cwd="site")
            cargo = pool.submit(output, *CARGO_REPORT)
            mise  = pool.submit(output, "mise", "outdated", "--bump", "--json")
            uv    = [
                pool.submit(output, "uv", "tree", "--depth", "1", "--outdated", *target)
                for target in [
                    ["--all-groups", "--frozen", "--project", "crate"],
                    *(["--script", script] for script in scripts)
                ]
            ]

        bun_row = (
            r"(?m)^\|\s*(\S+)(?: \(\w+\))?\s*\|"
            r"\s*(\S+)\s*\|\s*\S+\s*\|\s*(\d\S*)(?: \*)?\s*\|$"
        )
        cargo_line = (
            r"(?m)^\s*(?:Updating|Unchanged) (\S+) v([^\s+]+)\S*"
            r"(?: -> v(\S+))?(?: \(available: v([^\s,)]+)(, published)?[^)]*\))?$"
        )
        uv_line = r"(?m)^[\s│├└─]*(\S+) v(\S+)\b.*\(latest: v(\S+)\)$"
        crates  = [
            (name, old, new, available, bool(published))
            for name, old, new, available, published in (
                match.groups() for match in finditer(cargo_line, cargo.result())
            )
        ]
        found = [
            *(("bun", *match.groups()) for match in finditer(bun_row, bun.result())),
            *(
                ("cargo", name, old, new if young else available or new)
                for name, old, new, available, young in crates
            ),
            *(
                ("mise", key, tool["requested"], tool["latest"])
                for key, tool in from_json(mise.result()).items()
            ),
            *(
                ("uv", *match.groups())
                for each in uv
                for match in finditer(uv_line, each.result())
            )
        ]
        return cls(
            releases = {
                (source, canonicalize_name(name), current): newest
                for source, name, current, newest in found
                if newest and newest != current
            },
            withheld = {
                ("cargo", canonicalize_name(name), old): available
                for name, old, _, available, young in crates
                if young
            }
        )


@dataclass(frozen=True)
class Lift:
    """
    Holds one row of the table, meaning the pins it moves, the version they
    stand at and their newest release, when that release was published,
    the open Dependabot alerts the lift clears, and the text each written
    version becomes.
    """

    current   : str
    name      : str
    newest    : str
    pins      : tuple[Pin, ...]
    published : datetime | None
    targets   : dict[str, str]
    alerts    : tuple[int, ...] = ()
    left      : frozenset[Home] = frozenset()

    @property
    def edits(self) -> set[tuple[Home, str, str]]:
        """
        Lists each home this row moves beside the text its written version
        becomes and that version, including any upgraded home its command
        left behind for another platform.
        """
        return {
            (pin.home, self.targets[pin.written], pin.written)
            for pin in self.pins
            if pin.home and (not pin.upgraded or pin.home in self.left)
        }

    @property
    def major(self) -> bool:
        """
        Checks whether the lift changes the left-most non-zero part of the
        version, which is the minor part of a `0.x.y` release, the patch
        part of a `0.0.z` release, and the year of a calendar version.
        """
        current, newest = ordered(self.current).release, ordered(self.newest).release
        leading         = next(
            (index for index, part in enumerate(current) if part),
            len(current) - 1
        )
        return current[: leading + 1] != newest[: leading + 1]

    @classmethod
    def action(cls, pins: list[Pin], repo: str) -> "Lift | None":
        """
        Builds the row moving every home of the `repo` action from the
        commit it pins to the commit tagged by its newest release that
        `pinact`'s window has cleared, each shown as the most specific tag
        naming it, giving `None` where no release has cleared it.
        """
        commit = agreed(repo, pins)
        tags   = tagged(repo)
        if not (latest := release(repo)):
            return None
        current = max(
            (tag for tag, sha in tags.items() if sha == commit),
            default = commit[:12],
            key     = lambda tag: (ordered(tag), tag.count("."))
        )
        if tags[latest.version] == commit:
            return None

        return cls(
            current   = current,
            name      = repo,
            newest    = latest.version,
            pins      = tuple(pins),
            published = latest.published,
            targets   = {commit: tags[latest.version]}
        )

    def cells(self, now: datetime) -> list[str]:
        """
        Lists the cells of this row in the table's column order, counting
        the whole days between the newest release's publication and `now`,
        and leaving that cell empty where its registry reports no time.
        """
        return [
            f"`{self.name}`",
            f"`{self.current}`",
            f"`{self.newest}`",
            "yes" if self.major else "no",
            str((now - self.published).days) if self.published else "",
            ", ".join(f"#{number}" for number in self.alerts)
        ]

    def clearing(self, alerts: list[dict]) -> "Lift":
        """
        Copies this row carrying each of `alerts` it clears, meaning an
        alert on one of its packages whose first patched version the newest
        release reaches.
        """
        packages = {
            (pin.ecosystem, canonicalize_name(pin.package))
            for pin in self.pins
            if pin.ecosystem
        }
        cleared = tuple(
            alert["number"] for alert in alerts
            if (
                alert["dependency"]["package"]["ecosystem"],
                canonicalize_name(alert["dependency"]["package"]["name"])
            ) in packages
            if (patched := alert["security_vulnerability"]["first_patched_version"])
            if ordered(patched["identifier"]) <= ordered(self.newest)
        )
        return replace(self, alerts=cleared)

    def moved_to(
        self,
        version : str,
        left    : frozenset[Home] = frozenset()
    ) -> "Lift":
        """
        Builds this row with every home of its pins moving to `version`, as
        each home writes it, keeping each of `left` in its edits.
        """
        return replace(
            self,
            left    = self.left | left,
            targets = {
                pin.written: pin.home.shown(version) for pin in self.pins if pin.home
            }
        )

    @classmethod
    def of(cls, name: str, pins: list[Pin], reports: Reports) -> "Lift | None":
        """
        Builds the row lifting `pins` to their newest release, giving `None`
        where they already stand at it. The pins carrying a source of their
        own agree on the version they stand at, and where a report covers
        any of them, the reports give the newest release. A split tool must
        clear the cutoff on every platform.
        """
        if any(pin.source == "action" for pin in pins):
            return cls.action(pins, name)
        if name == RUFF:
            return cls.ruff(pins, reports)

        sourced = [pin for pin in pins if pin.source]
        current = agreed(name, sourced)
        covered = [pin for pin in sourced if pin.covered]
        found   = [(pin, Release(reports.newest(pin))) for pin in covered] or [
            (pin, pin.released()) for pin in sourced
        ]
        origin, newest = max(found, key=lambda each: ordered(each[1].version))
        if ordered(newest.version) <= ordered(current):
            return None

        left = frozenset()
        if tools := split_tools(covered):
            ceiling      = ordered(newest.version)
            available, _ = platform_releases(tools)
            version      = max(
                (each for each in available if ordered(each) <= ceiling),
                default = None,
                key     = ordered
            )
            if not version:
                return None
            if version != newest.version:
                left = frozenset(tool.home for tool in tools if tool.home)
            newest = available[version]
        elif covered:
            newest = origin.released(newest.version)
        return cls(
            current   = current,
            left      = left,
            name      = name,
            newest    = newest.version,
            pins      = tuple(pins),
            published = newest.published,
            targets   = {
                pin.written: pin.home.shown(newest.version) for pin in pins if pin.home
            }
        )

    @classmethod
    def ruff(cls, pins: list[Pin], reports: Reports) -> "Lift | None":
        """
        Builds the row moving the `ruff_*` crates to their newest release
        beside the `ruff` tool and the release `[package.metadata.ruff]`
        names, both of which move to the tag on the commit the newest crate
        was published from. A tag mise's `minimum_release_age` cutoff holds
        back from the tool takes no row until it clears.
        """
        crates  = [pin for pin in pins if pin.source == "cargo"]
        crate   = agreed(RUFF, crates)
        newest  = max((reports.newest(pin) for pin in crates), key=ordered)
        current = agreed(RUFF, [pin for pin in pins if pin.source != "cargo"])
        if newest == crate:
            return None

        commit = published_commit(crates[0].package, newest)
        named  = [tag for tag, sha in tagged("astral-sh/ruff").items() if sha == commit]
        if not named:
            raise SystemExit(
                f"no ruff release tags {commit}, the commit {newest} came from"
            )
        tag   = max(named, key=ordered)
        tools = (pin for pin in pins if pin.source == "mise")
        if any(ordered(tag) > ordered(reports.newest(tool)) for tool in tools):
            return None

        return cls(
            current   = current,
            name      = RUFF,
            newest    = tag,
            pins      = tuple(pins),
            published = crates[0].released(newest).published,
            targets   = {crate: newest, current: tag}
        )


def alerts() -> list[dict]:
    """
    Fetches every open Dependabot alert on the repository `gh` resolves,
    warning and returning none where `gh` cannot read them.
    """
    read = run(
        [
            "gh", "api", "--paginate",
            "--slurp", "repos/{owner}/{repo}/dependabot/alerts?state=open&per_page=100"
        ],
        capture_output = True,
        text           = True
    )
    if read.returncode:
        print(f"Dependabot alerts were not read: {read.stderr.strip()}", file=stderr)
        return []
    return [alert for page in from_json(read.stdout) for alert in page]


def attempt(holds: set[str], log: Path) -> bool:
    """
    Checks whether `mise ci` passes in a scratch clone of the checkout
    once every lift but `holds` is written there, logging each command the
    attempt runs and all it prints to `log`.
    """
    root = Path.cwd()
    with TemporaryDirectory(prefix="prose-lift.") as scratch, log.open("w") as out:
        clone = Path(scratch, "clone")
        output("git", "clone", "--quiet", "--shared", str(root), str(clone))
        carry(clone, root)

        step = partial(logged, clone, environment=isolated(clone, root), out=out)
        if not step(["mise", "run", "lock:lift", "--write", *flagged("--hold", holds)]):
            return False
        return step(["mise", "run", "ci"])


def bare(tool: str) -> str:
    """
    Strips the backend and owner from the name of the mise `tool`, so
    `aqua:mitsuhiko/insta` reads as `insta`.
    """
    return tool.rpartition(":")[2].rpartition("/")[2]


def carry(clone: Path, root: Path):
    """
    Copies every file the checkout at `root` changes from its `HEAD`, along
    with every untracked file git does not ignore, into `clone`, and removes
    there each tracked file the checkout deleted.
    """
    changed = output("git", "diff", "--name-only", "--no-renames", "-z", "HEAD")
    added   = output("git", "ls-files", "--exclude-standard", "--others", "-z")
    for path in filter(None, {*changed.split("\0"), *added.split("\0")}):
        target = clone / path
        if (root / path).exists():
            target.parent.mkdir(exist_ok=True, parents=True)
            copy2(root / path, target, follow_symlinks=False)
        else:
            target.unlink(missing_ok=True)


@cache
def publish_age() -> str:
    """
    Reads the `global-min-publish-age` the `[registry]` table of
    `.cargo/config.toml` sets, empty where it sets none.
    """
    return (
        nested(("registry", "global-min-publish-age"), toml(".cargo/config.toml")) or ""
    )


@cache
def window(source: str) -> str:
    """
    Reads the release age window of a lockfile's manager: the
    `minimumReleaseAge` seconds `site/bunfig.toml` sets for `bun`, or the
    `exclude-newer` duration `crate/pyproject.toml` sets for `uv`.
    """
    if source == "bun":
        seconds = nested(("install", "minimumReleaseAge"), toml("site/bunfig.toml"))
        return f"{seconds} seconds"
    return nested(("tool", "uv", "exclude-newer"), toml("crate/pyproject.toml")) or ""


@cache
def cutoff() -> str:
    """
    Reads mise's effective release window, falling back to the project's
    setting if the command fails or prints no value.
    """
    read = run(
        ["mise", "settings", "get", "minimum_release_age"],
        capture_output = True,
        text           = True
    )
    if read.returncode == 0 and read.stdout.strip():
        return read.stdout.strip()
    if age := nested(("settings", "minimum_release_age"), toml(CONFIG)):
        return age
    raise SystemExit("cannot determine mise's minimum_release_age")


def downloaded(url: str) -> bytes:
    """
    Downloads the body at `url` under the user agent crates.io asks every
    API client to send, decompressing it where the server gzipped it.
    """
    request = Request(url, headers={"Accept-Encoding": "gzip", "User-Agent": AGENT})
    with urlopen(request, timeout=120) as response:
        body    = response.read()
        encoded = response.headers.get("Content-Encoding") == "gzip"
    return decompress(body) if encoded else body


def fetched(url: str) -> dict:
    """
    Fetches the JSON document at `url`.
    """
    return from_json(downloaded(url))


def split_tools(pins: Iterable[Pin]) -> tuple[Pin, ...]:
    """
    Returns the mise declarations of a tool split across platforms.
    """
    tools = tuple(pin for pin in pins if pin.source == "mise")
    return tools if len(tools) > 1 else ()


@cache
def platform_releases(tools: tuple[Pin, ...]) -> tuple[dict[str, Release], list[Held]]:
    """
    Separates a split tool's available releases from those still waiting
    for a backend. Both the publication and the end of the cooldown use the
    latest date across platforms. A missing date keeps the release on hold
    indefinitely.
    """
    listings = defaultdict(dict)
    for tool in tools:
        age = tool.minimum_age
        for release in tool.releases():
            listings[release.version][tool] = release, release.cleared(age)
    first     = tools[0]
    current   = ordered(first.written)
    available = {}
    held      = []
    now       = datetime.now(UTC)
    for version, backends in listings.items():
        key = ordered(version)
        if key <= current or (key.is_prerelease and not current.is_prerelease):
            continue
        dates  = [date for _, date in backends.values() if date is not None]
        clears = max(dates) if len(dates) == len(tools) else None
        if clears is None or clears > now:
            held.append(Held(clears, first.name, version))
        else:
            published = max(release.published for release, _ in backends.values())
            available[version] = Release(version, published)
    return available, held


def flagged(option: str, values: set[str]) -> list[str]:
    """
    Places `option` ahead of each of `values` in sorted order, the way a
    command takes a flag once per value.
    """
    return [each for value in sorted(values) for each in (option, value)]


def followed(lifts: list[Lift], source: str, versions: dict[str, str]) -> list[Lift]:
    """
    Moves each of `lifts` holding a pin of `source` whose package `versions`
    names to that version, so every home of the row follows the version
    the command of that source wrote. Where a row carries several homes of
    `source`, as platform-split mise tools do, the version that moved leads
    and any home the command left at its old version stays for the lift
    to write.
    """
    updated = []
    for lift in lifts:
        matching = [
            each for each in lift.pins
            if each.source == source and each.package in versions
        ]
        if not matching:
            updated.append(lift)
            continue
        changed = [
            versions[each.package] for each in matching
            if versions[each.package] != each.written
        ]
        version = (
            max(changed, key=ordered) if changed else versions[matching[0].package]
        )
        if changed and source == "mise":
            tools = split_tools(lift.pins)
            if (
                len(set(changed)) > 1
                or (tools and version not in platform_releases(tools)[0])
            ):
                raise SystemExit(
                    f"{lift.name} {version} is not eligible on all platforms"
                )
        left = frozenset(
            each.home for each in matching
            if each.home and each.upgraded
            if versions[each.package] == each.written != version
        )
        updated.append(lift.moved_to(version, left))
    return updated


def index(crate: str) -> str:
    """
    Builds the URL of `crate`'s file in the crates.io sparse index, which
    shards its path by the length and leading letters of the lowercased
    name.
    """
    name = crate.lower()
    if len(name) < 3:
        shard = f"{len(name)}"
    elif len(name) == 3:
        shard = f"3/{name[0]}"
    else:
        shard = f"{name[:2]}/{name[2:4]}"
    return f"{CRATES}/{shard}/{name}"


def isolated(clone: Path, root: Path) -> dict[str, str]:
    """
    Builds the environment a command in `clone` runs under, which is this
    task's own without the variables the checkout's mise config and its
    task runner set and without each `PATH` entry inside the checkout, so
    mise sets the clone's own in their place. The clone's config is trusted
    for those commands alone, and `gh` reads the repository the checkout's
    remote names.
    """
    dropped = {*toml(CONFIG).get("env", {}), "MISE_ORIGINAL_CWD", "VIRTUAL_ENV"} - {"_"}
    kept    = {
        name: value for name, value in environ.items()
        if name not in dropped
        if not name.startswith(("MISE_CONFIG_", "MISE_PROJECT_", "MISE_TASK_"))
    }
    paths = [
        entry for entry in environ.get("PATH", "").split(pathsep)
        if not Path(entry).resolve().is_relative_to(root.resolve())
    ]
    named = run(
        ["gh", "repo", "view", "--json", "nameWithOwner", "--jq", ".nameWithOwner"],
        capture_output = True,
        text           = True
    )
    return {
        **kept,
        **({"GH_REPO": named.stdout.strip()} if named.returncode == 0 else {}),
        "MISE_TRUSTED_CONFIG_PATHS": str(clone),
        "PATH": pathsep.join(paths)
    }


def logged(
    clone       : Path,
    command     : list[str],
    environment : dict[str, str],
    out         : TextIO
) -> bool:
    """
    Checks whether `command` passes in `clone` under `environment`, writing
    the command and everything it prints to `out`.
    """
    print(f"$ {join(command)}", file=out, flush=True)
    return run(
        command,
        cwd    = clone,
        env    = environment,
        stderr = STDOUT,
        stdout = out
    ).returncode == 0


def main():
    """
    Prints the table, then tries and writes the lifts the flags ask for.
    """
    parser = ArgumentParser(prog="mise lift", description=__doc__.split("\n\n")[0])
    parser.add_argument("--hold", action="append", default=[], metavar="PIN")
    parser.add_argument("--try", action="store_true", dest="trial")
    parser.add_argument("--write", action="store_true")
    flags = parser.parse_args()

    lifts, held = table()
    print(rendered(lifts, datetime.now(UTC)))
    if held:
        print(f"\n{waiting(held)}")
    if unknown := sorted(set(flags.hold) - {lift.name for lift in lifts}):
        parser.error(f"--hold names pins the table omits: {', '.join(unknown)}")

    holds = set(flags.hold)
    if flags.trial and any(lift.name not in holds for lift in lifts):
        holds = tried(holds, lifts)
    if flags.write and (moving := [lift for lift in lifts if lift.name not in holds]):
        write(moving)


def matched(path: str, pattern: str) -> str:
    """
    Finds the first capture of `pattern` in the file at `path`.
    """
    if found := search(pattern, read(path)):
        return found[1]
    raise SystemExit(f"no match for {pattern!r} in {path}")


def nested(keys: tuple[str, ...], mapping: dict) -> object:
    """
    Looks up the value `keys` reach in `mapping`, giving `None` where one of
    them is missing.
    """
    return reduce(
        lambda node, key: node.get(key) if isinstance(node, dict) else None,
        keys,
        mapping
    )


def ordered(version: str) -> Version:
    """
    Builds a key ordering `version` among the releases of its package,
    reading anything that is no PEP 440 version, such as an untagged commit,
    as `0`.
    """
    try:
        return Version(version)
    except InvalidVersion:
        return Version("0")


def output(*command: str, cwd: str | Path | None = None) -> str:
    """
    Keeps diagnostics separate from JSON reports. Text reports include
    stderr because Cargo prints its updates there.
    """
    diagnostics = None if "--json" in command else STDOUT
    ran         = run([*command], cwd=cwd, stderr=diagnostics, stdout=PIPE, text=True)
    if ran.returncode:
        raise SystemExit(f"{join(command)} exited {ran.returncode}:\n{ran.stdout}")
    return ran.stdout


def packument(name: str) -> dict:
    """
    Fetches the npm registry's document for the package `name`.
    """
    return fetched(f"https://registry.npmjs.org/{quote(name, safe='@')}")


def published_commit(crate: str, version: str) -> str:
    """
    Reads the commit the crate `version` was published from, which cargo
    records in `.cargo_vcs_info.json` inside the archive it uploads.
    """
    archive = f"https://static.crates.io/crates/{crate}/{crate}-{version}.crate"
    with open_tar(fileobj=BytesIO(downloaded(archive))) as tar:
        recorded = tar.extractfile(f"{crate}-{version}/.cargo_vcs_info.json")
        return from_json(recorded.read())["git"]["sha1"]


def read(path: str) -> str:
    """
    Reads the text of the file at `path`.
    """
    return Path(path).read_text(encoding="utf-8")


def toml(path: str) -> dict:
    """
    Parses the TOML file at `path` into its mapping.
    """
    return from_toml(read(path))


@cache
def published(repo: str) -> list[Release]:
    """
    Lists every published, non-prerelease GitHub release of `repo`, its
    version being the tag the release names.
    """
    return [
        Release(each["tag_name"], stamp(each["published_at"]))
        for page in from_json(
            output("gh", "api", "--paginate", "--slurp", f"repos/{repo}/releases")
        )
        for each in page
        if not each["draft"] and not each["prerelease"]
    ]


def release(repo: str) -> Release | None:
    """
    Picks the highest version among the releases of `repo` that `pinact`'s
    window has cleared, as `pinact` does, giving `None` where none has.
    """
    now = datetime.now(UTC)
    return max(
        (
            each for each in published(repo)
            if (each.cleared(f"{PINACT} days") or now) <= now
        ),
        default = None,
        key     = lambda each: ordered(each.version)
    )


def agreed(name: str, pins: list[Pin]) -> str:
    """
    Reads the version every one of `pins` is written at, stopping the task
    where two homes of the `name` row disagree.
    """
    if len(written := {pin.written for pin in pins}) != 1:
        homes = sorted(
            f"{pin.home.path if pin.home else 'a lockfile'} at {pin.written}"
            for pin in pins
        )
        raise SystemExit(f"the homes of {name} disagree: {', '.join(homes)}")
    return written.pop()


def cargo_pins() -> Iterator[Pin]:
    """
    Yields the pin of every crate a Cargo manifest of the workspace
    names with a version, the `ruff_*` crates under one row, beside
    the `rust-version` the workspace declares and the ruff release
    `[package.metadata.ruff]` names.
    """
    members = toml("Cargo.toml")["workspace"]["members"]
    for path in ["Cargo.toml", *(f"{member}/Cargo.toml" for member in members)]:
        manifest = toml(path)
        for keys in DEPENDENCIES:
            for crate, spec in (nested(keys, manifest) or {}).items():
                if version := spec.get("version") if isinstance(spec, dict) else spec:
                    yield Pin(
                        home    = Home(path, keys=(*keys, crate)),
                        name    = RUFF if crate.startswith(f"{RUFF}_") else crate,
                        package = crate,
                        source  = "cargo",
                        written = version.lstrip("=^~ ")
                    )
        for keys, name in [
            (("package", "metadata", RUFF, "release"), RUFF),
            (("package", "rust-version"), "rust"),
            (("workspace", "package", "rust-version"), "rust")
        ]:
            if isinstance(version := nested(keys, manifest), str):
                yield Pin(Home(path, keys=keys), name, name, "", version)


def mise_pins() -> list[Pin]:
    """
    Reads the pin of every tool the mise config declares, named without its
    backend and owner.
    """
    return [
        Pin(
            home    = Home(CONFIG, keys=("tools", tool)),
            name    = bare(tool),
            package = tool,
            source  = "mise",
            written = spec["version"] if isinstance(spec, dict) else spec
        )
        for tool, spec in toml(CONFIG)["tools"].items()
    ]


def pins() -> list[Pin]:
    """
    Collects every pin the checkout writes, read from the mise config, the
    Cargo manifests, the docs site's manifest, the Python project and each
    task script's PEP 723 block, the workflows and composite actions, and
    the README's Rust badge.
    """
    badge = ".github/README.md"
    return [
        *mise_pins(),
        *cargo_pins(),
        *site_pins(),
        *python_pins(),
        *workflow_pins(),
        Pin(
            home    = Home(badge, parts=2, pattern=r"(?m)^.*\brust\.svg\b.*$"),
            name    = "rust",
            package = "rust",
            source  = "",
            written = matched(badge, r"rust\.svg.*?!\[(\d+\.\d+)\+\]")
        )
    ]


def padded(rows: list[list[str]]) -> str:
    """
    Renders `rows` as a Markdown table headed by its first row, each column
    padded to its widest cell.
    """
    widths = [max(map(len, column)) for column in zip(*rows)]
    lines  = [
        "| " + " | ".join(cell.ljust(width) for cell, width in zip(row, widths)) + " |"
        for row in rows
    ]
    lines.insert(1, "|" + "|".join("-" * (width + 2) for width in widths) + "|")
    return "\n".join(lines)


def rendered(lifts: list[Lift], now: datetime) -> str:
    """
    Renders `lifts` as a Markdown table giving each release's age at `now`,
    or as a sentence saying no pin trails its newest release.
    """
    if not lifts:
        return "Every pin stands at its newest release."

    header = [
        "**Pin**", "**Current**", "**Newest**",
        "**Major**", "**Days Old**", "**Alerts Cleared**"
    ]
    return padded([header, *(lift.cells(now) for lift in lifts)])


def python_pins() -> Iterator[Pin]:
    """
    Yields the pin of every requirement the Python project names, an
    exact one written in `crate/pyproject.toml` and any other held by
    `crate/uv.lock` alone, beside every exact requirement a task script's
    PEP 723 block names.
    """
    path    = "crate/pyproject.toml"
    project = toml(path)
    locked  = {
        canonicalize_name(package["name"]): package["version"]
        for package in toml("crate/uv.lock")["package"]
        if "version" in package
    }
    for requirement in project["build-system"].get("requires", []):
        if pin := Pin.from_requirement(path, requirement, "pypi"):
            yield pin
    for requirement in [
        *project["project"].get("dependencies", []),
        *(
            entry for group in project.get("dependency-groups", {}).values()
            for entry in group if isinstance(entry, str)
        )
    ]:
        if not (pin := Pin.from_requirement(path, requirement, "uv")):
            name = canonicalize_name(Requirement(requirement).name)
            pin  = Pin(None, name, name, "uv", locked[name])
        yield pin

    scripts = output("git", "grep", "-l", "-e", "^# /// script$", "--", ".mise").split()
    for script in scripts:
        block    = search(SCRIPT_BLOCK, read(script))
        metadata = from_toml(sub(r"(?m)^# ?", "", block["content"]))
        for requirement in metadata.get("dependencies", []):
            if pin := Pin.from_requirement(script, requirement, "uv"):
                yield pin


def stamp(text: str | None) -> datetime | None:
    """
    Parses the time an ISO 8601 `text` names as a UTC time, reading a time
    that names no zone as UTC already, giving `None` where there is no text.
    """
    if not text:
        return None
    parsed = datetime.fromisoformat(text)
    return parsed.astimezone(UTC) if parsed.tzinfo else parsed.replace(tzinfo=UTC)


def table() -> tuple[list[Lift], list[Held]]:
    """
    Builds one row per name whose pins trail their newest release, sorted
    by name, each carrying the open Dependabot alerts its lift clears,
    beside each newer release a cooldown holds back from a tool, a crate, a
    docs-site package, or a crate package, sorted by name and version, one
    entry per row and release. Split tools wait for every platform, while
    other rows give the earliest time any of their pins clears.
    """
    found   = pins()
    reports = Reports.read(sorted({pin.script for pin in found} - {None}))
    grouped = defaultdict(list)
    for pin in found:
        grouped[pin.name].append(pin)

    split = {
        name: tools for name, group in grouped.items() if (tools := split_tools(group))
    }
    cooled = {pin.reported: pin for pin in found
        if not (pin.source == "mise" and pin.name in split)
        if pin.windowed in {
            "action", "bun", "cargo", "mise", "uv"
        }}
    with ThreadPoolExecutor() as pool:
        newer = chain(
            pool.map(lambda pin: pin.held(reports), cooled.values()),
            pool.map(lambda tools: platform_releases(tools)[1], split.values())
        )
        held = sorted(
            {
                (each.name, each.version): each
                for each in sorted(
                    chain.from_iterable(newer),
                    key = lambda each: each.clears or datetime.max.replace(tzinfo=UTC),
                    reverse = True
                )
            }.values(),
            key = lambda each: (each.name, ordered(each.version))
        )

    rows = (Lift.of(name, each, reports) for name, each in sorted(grouped.items()))
    if not (lifts := [*filter(None, rows)]):
        return [], held
    open_alerts = alerts()
    return [lift.clearing(open_alerts) for lift in lifts], held


def tagged(repo: str) -> dict[str, str]:
    """
    Maps every tag of the GitHub `repo` to the commit it names, reading an
    annotated tag as the commit beneath it. `ls-remote` lists that commit
    under the tag's name followed by `^{}`, which sorts after the tag
    itself.
    """
    listed = output("git", "ls-remote", "--tags", f"https://github.com/{repo}")
    refs   = sorted(
        (ref.removeprefix("refs/tags/"), sha)
        for sha, ref in (line.split("\t") for line in listed.splitlines())
    )
    return {tag.removesuffix("^{}"): sha for tag, sha in refs}


def passing(holds: set[str], logs: Path, named: str) -> bool:
    """
    Checks whether the attempt holding back `holds` passes, logging it to
    a file under `logs` that takes its name from `named` and printing the
    result beside that file's path.
    """
    log    = logs / (sub(r"[^\w.-]+", "-", named) + ".log")
    passed = attempt(holds, log)
    print(f"{'passed' if passed else 'failed'} {named}, logged at {log}")
    return passed


def tried(holds: set[str], lifts: list[Lift]) -> set[str]:
    """
    Finds the holds a trial settles on, which are `holds` where the attempt
    moving every other lift passes. An attempt holding back every major lift
    follows, and the task stops where it fails or no major lift is left to
    hold back. Otherwise the first attempt to pass holding back one major
    lift gives the holds, or every major lift stays held back where none
    does.
    """
    logs     = LOGS / datetime.now(UTC).strftime("%Y%m%dT%H%M%SZ")
    majors   = [lift.name for lift in lifts if lift.major and lift.name not in holds]
    withheld = holds.union(majors)
    logs.mkdir(parents=True)

    if passing(holds, logs, "with every lift"):
        return holds
    if len(majors) == 1 and passing(withheld, logs, f"holding back {majors[0]}"):
        return withheld
    if len(majors) < 2 or not passing(withheld, logs, "holding back every major lift"):
        raise SystemExit(
            "the failure remains with every major lift held back, so nothing is written"
        )

    for major in majors:
        if passing(held := holds | {major}, logs, f"holding back {major}"):
            return held
    print("no single hold passed, so every major lift stays held back")
    return withheld


def site_pins() -> list[Pin]:
    """
    Reads the pin of every package the docs site's manifest declares,
    of each `overrides` entry, which no report covers where it names no
    declared package, and of each `patchedDependencies` key.
    """
    path     = "site/package.json"
    manifest = from_json(read(path))
    declared = manifest.get("dependencies", {}) | manifest.get("devDependencies", {})
    entries  = [
        *((name, version, "bun") for name, version in declared.items()),
        *(
            (name, version, "bun" if name in declared else "npm")
            for name, version in manifest.get("overrides", {}).items()
        )
    ]
    return [
        *(
            Pin(
                Home(path, pattern=rf'"{escape(name)}"\s*:\s*"[^"]*"'),
                name,
                name,
                source,
                version
            )
            for name, version, source in entries
        ),
        *(
            Pin(Home(path, pattern=rf'"{escape(key)}"'), name, name, "bun", version)
            for key in manifest.get("patchedDependencies", {})
            for name, _, version in [key.rpartition("@")]
        )
    ]


def upgraded(lifts: list[Lift]) -> list[Lift]:
    """
    Moves each tool, site package, and Action the `lifts` name through
    the command that owns it, which is `mise upgrade --bump`, `bun update
    --latest`, and `pinact run --update --min-age 3`, each under its own
    release window, and reads back the version each command wrote, so every
    other home of the row follows it. A site package on a prerelease stays
    with the lift, since `bun update --latest` keeps its prerelease track,
    and a site package's manifest keeps its own layout.
    """
    moved = [pin for lift in lifts for pin in lift.pins]
    tools = {
        pin.package for lift in lifts for pin in lift.pins
        if pin.source == "mise" and pin.upgraded and pin.home not in lift.left
    }
    if tools:
        files = (Path(CONFIG), Path(".mise/mise.lock"))
        saved = {path: path.read_bytes() for path in files if path.exists()}
        try:
            output("mise", "upgrade", "--bump", *sorted(tools))
            lifts = followed(
                lifts    = lifts,
                source   = "mise",
                versions = {
                    pin.package: pin.written
                    for pin in mise_pins()
                    if pin.package in tools
                }
            )
        except (Exception, SystemExit):
            for path, contents in saved.items():
                path.write_bytes(contents)
            raise

    if actions := {pin.package for pin in moved if pin.source == "action"}:
        output(
            "mise",
            "x",
            "--",
            "pinact",
            "run",
            "--update",
            "--min-age",
            str(PINACT),
            *flagged("--include", {f"^{escape(repo)}(/|$)" for repo in actions})
        )
        lifts = followed(
            lifts    = lifts,
            source   = "action",
            versions = {
                pin.package: pin.written
                for pin in workflow_pins()
                if pin.source == "action" and not pin.anchored
            }
        )

    stable = {
        pin.package for pin in moved
        if pin.source == "bun" and not ordered(pin.written).is_prerelease
    }
    if not stable:
        return lifts
    path   = Path("site/package.json")
    before = read(str(path))
    output("bun", "update", "--latest", *sorted(stable), cwd="site")
    after = from_json(read(str(path)))
    path.write_text(before, encoding="utf-8")
    chosen = after.get("dependencies", {}) | after.get("devDependencies", {})
    return followed(
        lifts    = lifts,
        source   = "bun",
        versions = {name: version.lstrip(
            "^~"
        ) for name, version in chosen.items() if name in stable}
    )


def waiting(held: list[Held]) -> str:
    """
    Renders the Markdown table listing each release in `held` beside when
    its cooldown clears it, under a sentence naming each window.
    """
    header = ["**Pin**", "**Release**", "**Clears**"]
    listed = padded([header, *(each.cells() for each in held)])
    return (
        "mise's `minimum_release_age`, Cargo's `global-min-publish-age`, bun's "
        "`minimumReleaseAge`, uv's `exclude-newer`, and `pinact`'s `--min-age` "
        f"hold these releases back from every write until each clears:\n\n{listed}"
    )


def workflow_pins() -> Iterator[Pin]:
    """
    Yields the pin of every third-party action a workflow or composite
    action uses by commit, named for its repository, beside each input in
    `INPUTS` that names a tool's version.
    """
    for path in sorted(map(str, Path(".github").rglob("*.y*ml"))):
        text = read(path)
        for match in finditer(USES, text):
            repo = match["repo"]
            home = Home(path, pattern=rf"{escape(repo)}(?:/[\w./-]*)?@[0-9a-f]{{40}}")
            yield Pin(
                home,
                repo,
                repo,
                "action",
                match["written"],
                bool(match["anchor"])
            )
        for key, (name, source) in INPUTS.items():
            for match in finditer(rf'\b{key}\s*:\s*"?v?(\d[^"\s]*)"?', text):
                home = Home(path, pattern=rf"\b{key}\s*:\s*\S+")
                yield Pin(home, name, name, source, match[1])


def write(lifts: list[Lift]):
    """
    Writes each of `lifts` into every home of its pins the commands of
    `upgraded` leave, locks and installs the tools a lifted mise pin names,
    moves each lifted package in its manager's lockfile under the written
    toolset, and runs `mise relock`. Where the `python` pin moves, it
    removes the virtualenv the mise config declares, which mise creates
    again on the new Python the next time it loads the config.
    """
    edits = defaultdict(set)
    for home, new, old in (edit for lift in upgraded(lifts) for edit in lift.edits):
        edits[home.path].add((home, new, old))

    for path, changes in sorted(edits.items()):
        text = read(path)
        for home, new, old in changes:
            text = home.rewrite(new, old, text)
        Path(path).write_text(text, encoding="utf-8")

    moved  = [pin for lift in lifts for pin in lift.pins]
    crates = {f"{pin.package}@{pin.written}" for pin in moved if pin.source == "cargo"}
    locked = {
        canonicalize_name(pin.package) for pin in moved
        if pin.source == "uv" and not pin.script
    }
    if any(pin.source == "mise" for pin in moved):
        output("mise", "lock")
        output("mise", "install")
    if any(pin.source == "mise" and pin.name == "python" for pin in moved):
        rmtree(
            nested(("env", "_", "python", "venv", "path"), toml(CONFIG)),
            ignore_errors = True
        )
    if crates:
        output("mise", "x", "--", "cargo", "update", *flagged("--package", crates))
    if locked:
        packages = flagged("--upgrade-package", locked)
        output("mise", "x", "--", "uv", "lock", "--project", "crate", *packages)
    print(output("mise", "run", "--force", "lock:sync"), end="")


if __name__ == "__main__":

    main()
