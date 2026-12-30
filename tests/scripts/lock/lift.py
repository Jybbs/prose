"""
Pins the pins `lock:lift` reads from each home, the reports and registries
it reads their newest releases from, the releases mise's cutoff and Cargo's
cooldown hold back, the rows and the tables it prints, the holds it accepts,
the attempts its trial runs, and what its write changes.
"""

from collections.abc   import Callable
from contextlib        import AbstractContextManager, nullcontext
from datetime          import UTC, datetime, timedelta
from gzip              import compress
from io                import BytesIO, StringIO
from json              import dumps
from pathlib           import Path
from pytest            import CaptureFixture, MonkeyPatch, fixture, mark, param, raises
from pytest_subprocess import FakeProcess
from subprocess        import run
from tarfile           import TarInfo, open as tar_open
from types             import ModuleType

BUN      = ["bun", "update", "--latest", "vite"]
CRATES   = "https://index.crates.io/to/ml/toml"
CUTOFF   = ["mise", "settings", "get", "minimum_release_age"]
EVERY    = "with-every-lift"
MAJORS   = "holding-back-every-major-lift"
NAMED    = ["gh", "repo", "view", "--json", "nameWithOwner", "--jq", ".nameWithOwner"]
NEW      = "b" * 40
OLD      = "a" * 40
PYPI     = "https://pypi.org/pypi/toml"
REMOTE   = ["mise", "ls-remote", "--json", "--minimum-release-age", "0s", "rust"]
SCRIPTS  = ["git", "grep", "-l", "-e", "^# /// script$", "--", ".mise"]
STOPPED  = "the failure remains with every major lift held back, so nothing is written"
SYNC     = ["mise", "run", "--force", "lock:sync"]
TOOLS    = [["mise", "lock"], ["mise", "install"]]
UNTAGGED = "c" * 40
UPGRADE  = ["mise", "upgrade", "--bump", "maturin"]
TREE     = {
    ".github/README.md": (
        "[![Rust](rust.svg)![1.98+](https://img.shields.io/badge/1.98+-8a80cb)]"
        "(https://www.rust-lang.org/)\n"
        "[![Python](python.svg)![3.10+](https://img.shields.io/badge/3.10+-8a80cb)]\n"
    ),

    ".github/actions/wheel/action.yml":
        'with:\n  maturin-version : v1.15.0\n  wranglerVersion : "4.137.0"\n',

    ".github/workflows/ci.yml": (
        f"steps:\n  - uses : &restore actions/cache/restore@{OLD}\n"
        f"  - uses : actions/cache/save@{OLD}\n  - uses : $/.github/actions/wheel\n"
    ),

    ".mise/config.toml": (
        'min_version = "2026.9.18"\n\n'
        '[env]\n_.python.venv = { path = "crate/.venv" }\nPROBE = "on"\n\n[tools]\n'
        '"aqua:mitsuhiko/insta" = { version = "1.48.0", os = ["macos"] }\n'
        'maturin                = "1.15.0"\n'
        'ruff                   = "0.15.22"\n'
        'rust                   = { version = "1.98.1", profile = "minimal" }\n'
    ),

    ".mise/tasks/repo/audit.py": (
        "#!/usr/bin/env -S uv run --script\n# /// script\n"
        '# requires-python = ">=3.11"\n'
        '# dependencies = ["PyYAML==6.0.3", "jinja2>=3"]\n'
        "# ///\n"
    ),

    "Cargo.toml": (
        '[workspace]\nmembers = ["crate"]\n\n[workspace.dependencies]\n'
        'ruff_python_ast = "=0.0.5"\nruff_text_size  = "=0.0.5"\n'
        'serde           = { version = "1.0.229", features = ["derive"] }\n\n'
        '[workspace.package]\nrust-version = "1.98.1"\n\n'
        "[profile.dev.package]\ninsta = { opt-level = 2 }\n"
    ),

    "crate/Cargo.toml": (
        '[package]\nname                   = "prose"\nrust-version.workspace = true\n\n'
        '[package.metadata.ruff]\nrelease = "0.15.22"\n\n'
        "[dependencies]\nserde        = { workspace = true }\n"
        'wasm-bindgen = "=0.2.128"\n\n'
        '[dev-dependencies]\ninsta = { version = "1.48.0", features = ["glob"] }\n'
    ),

    "crate/pyproject.toml": (
        '[build-system]\nrequires = ["maturin==1.15.0", "setuptools>=61"]\n\n'
        '[project]\nname = "prose-formatter"\ndependencies = ["tomli==2.2.1"]\n\n'
        '[dependency-groups]\ntest = ["pytest", { include-group = "other" }]\n'
    ),

    "crate/uv.lock": (
        '[[package]]\nname   = "prose-formatter"\nsource = { editable = "." }\n\n'
        '[[package]]\nname    = "pytest"\nversion = "9.1.1"\n'
    ),

    "site/package.json": (
        '{\n  "overrides": {\n    "shiki" : "4.4.3",\n    "vite"  : "8.3.0"\n  },\n'
        '  "devDependencies": {\n    "vite" : "8.3.0"\n  },\n'
        '  "patchedDependencies": {\n    "vite@8.3.0": "patches/vite.patch"\n  }\n}\n'
    )
}
WHEN = datetime(2026, 10, 1, tzinfo=UTC)


@fixture
def lift(task: Callable[[str], ModuleType]) -> ModuleType:
    """
    Loads the `lock:lift` script.
    """
    return task("lock/lift")


@fixture
def logs(
    breaking    : set[str],
    lift        : ModuleType,
    monkeypatch : MonkeyPatch,
    tmp_path    : Path
) -> list[Path]:
    """
    Fakes `attempt` to record its log in the list the case reads, passing
    exactly where it holds back every name in `breaking`.
    """
    recorded = []
    monkeypatch.setattr(lift, "LOGS", tmp_path)
    monkeypatch.setattr(
        lift,
        "attempt",
        lambda holds, log: recorded.append(log) or breaking <= holds
    )
    return recorded


@fixture
def released(lift: ModuleType, monkeypatch: MonkeyPatch) -> list[tuple]:
    """
    Fakes the registry lookup to record each package and version it is
    asked for in the list the case reads, answering that version, published
    at `WHEN`.
    """
    asked = []

    def lookup(pin: object, version: str | None = None) -> object:
        """
        Records the package and version a release is looked up for and
        returns it, published at `WHEN`.
        """
        asked.append((pin.package, version))
        return lift.Release(version, WHEN)

    monkeypatch.setattr(lift.Pin, "released", lookup)
    return asked


@fixture
def tree(workdir: Callable[[dict[str, str]], Path]) -> Path:
    """
    Writes a working tree holding every kind of home `lock:lift` reads, and
    makes it the current directory.
    """
    return workdir(TREE)


def lifting(lift: ModuleType, names: list[str]) -> list:
    """
    Builds a row for each of `names`, every one a major lift but `serde`.
    """
    return [
        row(
            current = "1.0.0",
            lift    = lift,
            name    = name,
            newest  = "1.0.1" if name == "serde" else "2.0.0"
        )
        for name in names
    ]


def pin(
    lift    : ModuleType,
    name    : str,
    source  : str,
    written : str,
    **home
) -> object:
    """
    Builds a pin of the package `name` at `written`, whose home is the file
    and keys or pattern `home` names, or none where `home` is empty.
    """
    return lift.Pin(lift.Home(**home) if home else None, name, name, source, written)


def row(
    lift    : ModuleType,
    name    : str,
    *,
    current : str,
    newest  : str,
    **fields
) -> object:
    """
    Builds a row lifting the package `name` from `current` to `newest`,
    published at `WHEN`.
    """
    return lift.Lift(
        **{
            "current"   : current,
            "name"      : name,
            "newest"    : newest,
            "published" : WHEN,
            "pins"      : (),
            "targets"   : {current: newest},
            **fields
        }
    )


@mark.parametrize(
    ("commit", "latest", "lifted"),
    [
        param(OLD, "v5.0.1", None, id = "current"),
        param(OLD, "v5.1.2", ("v5.0.1", "v5.1.2", {OLD: NEW}, False), id = "behind"),
        param(
            UNTAGGED,
            "v5.1.2",
            (UNTAGGED[:12], "v5.1.2", {UNTAGGED: NEW}, True),
            id = "untagged"
        )
    ]
)
def test_action_moves_the_pinned_commit_to_the_latest_release(
    commit      : str,
    latest      : str,
    lift        : ModuleType,
    lifted      : tuple | None,
    monkeypatch : MonkeyPatch
):
    """
    Pins that an action's row names the most specific tag on the commit it
    pins, or the commit's first twelve digits where no tag names it, and the
    latest release's tag, moving the commit to the one that release tags,
    and that an action pinned at its latest release takes no row.
    """
    pinned = [pin(
        lift    = lift,
        name    = "jdx/mise-action",
        source  = "action",
        written = commit
    )]
    monkeypatch.setattr(lift, "release", lambda repo: lift.Release(latest, WHEN))
    monkeypatch.setattr(
        lift,
        "tagged",
        lambda repo: {"v5": NEW, "v5.0.1": OLD, "v5.1.2": NEW}
    )

    found = lift.Lift.of("jdx/mise-action", pinned, lift.Reports({}))

    assert (found and (
        found.current, found.newest, found.targets, found.major
    )) == lifted


@mark.parametrize(
    ("wrote", "checked", "passed", "logged"),
    [
        param(0, 0, True, ["wrote", "$ mise run ci", "checked"], id = "pass"),
        param(0, 1, False, ["wrote", "$ mise run ci", "checked"], id = "ci fails"),
        param(1, 0, False, ["wrote"], id = "write fails")
    ]
)
def test_attempt_runs_ci_in_a_clone_carrying_the_checkout(
    checked     : int,
    fp          : FakeProcess,
    lift        : ModuleType,
    logged      : list[str],
    monkeypatch : MonkeyPatch,
    passed      : bool,
    tmp_path    : Path,
    tree        : Path,
    wrote       : int
):
    """
    Pins that an attempt clones the checkout at its `HEAD`, carries its
    changes into the clone, writes there every lift but its holds, and runs
    `mise ci`, logging each command and its output, that the attempt passes
    exactly where `mise ci` does, and that a write that fails ends the
    attempt before `mise ci` runs.
    """
    monkeypatch.setattr(lift, "isolated", lambda clone, root: {"PATH": "/bin"})
    fp.register(["git", "clone", "--quiet", "--shared", str(tree), fp.any()])
    fp.register(["git", "diff", "--name-only", "--no-renames", "-z", "HEAD"])
    fp.register(["git", "ls-files", "--exclude-standard", "--others", "-z"])
    fp.register(
        ["mise", "run", "lock:lift", "--write", "--hold", "ruff"],
        returncode = wrote,
        stdout     = "wrote\n"
    )
    fp.register(["mise", "run", "ci"], returncode=checked, stdout="checked\n")
    log = tmp_path / "attempt.log"

    assert lift.attempt({"ruff"}, log) is passed
    assert log.read_text().splitlines() == [
        "$ mise run lock:lift --write --hold ruff",
        *logged
    ]


def test_a_docs_site_override_pin_follows_the_bun_window(
    lift        : ModuleType,
    monkeypatch : MonkeyPatch,
    workdir     : Callable[[dict[str, str]], Path]
):
    """
    Pins that an `overrides` entry of the docs site's manifest,
    which no report covers, lifts to the newest stable release the
    `minimumReleaseAge` window has cleared and lists each younger release
    in the held table, whereas an `npm` pin elsewhere takes the `latest`
    dist-tag and holds nothing.
    """
    workdir({"site/bunfig.toml": "[install]\nminimumReleaseAge = 259200\n"})
    now   = datetime.now(UTC)
    times = {
        "4.6.0" : (now - timedelta(days=30)).isoformat(),
        "4.7.0" : (now - timedelta(hours=1)).isoformat()
    }
    monkeypatch.setattr(
        lift,
        "packument",
        lambda name: {
            "dist-tags" : {"latest": "4.7.0"},
            "time"      : times,
            "versions"  : dict.fromkeys(times, {})
        }
    )

    override = pin(
        lift    = lift,
        name    = "shiki",
        path    = "site/package.json",
        source  = "npm",
        written = "4.5.0"
    )
    other = pin(
        lift    = lift,
        name    = "wrangler",
        path    = ".github/workflows/ci.yml",
        source  = "npm",
        written = "4.5.0"
    )

    assert override.released().version == "4.6.0"
    assert [each.version for each in override.held(lift.Reports({}))] == ["4.7.0"]
    assert other.released().version == "4.7.0"
    assert other.held(lift.Reports({})) == []


@mark.parametrize(
    ("age", "published", "cleared"),
    [
        param("24h", WHEN, WHEN + timedelta(hours=24), id = "hours"),
        param("2w", WHEN, WHEN + timedelta(weeks=2), id = "weeks"),
        param("90s", WHEN, WHEN + timedelta(seconds=90), id = "seconds"),
        param("30m", WHEN, WHEN + timedelta(minutes=30), id = "minutes"),
        param("24 hours", WHEN, WHEN + timedelta(hours=24), id = "named"),
        param("1 day", WHEN, WHEN + timedelta(days=1), id = "singular"),
        param("6mo", WHEN, None, id = "months"),
        param("3 months", WHEN, None, id = "named months"),
        param("1y", WHEN, None, id = "year"),
        param("1h30m", WHEN, None, id = "compound"),
        param("2024-06-01", WHEN, None, id = "date"),
        param("24h", None, None, id = "unreported")
    ]
)
def test_cleared_counts_a_cutoff_of_seconds_through_weeks_from_publication(
    age       : str,
    cleared   : datetime | None,
    lift      : ModuleType,
    published : datetime | None
):
    """
    Pins that a cutoff counted in seconds, minutes, hours, days, or weeks,
    by the unit's initial or its name, clears a release that long after
    it was published, and that a cutoff given as a date, a span of months
    or years, or a compound span, or a release reporting no time, has no
    clearing time.
    """
    assert lift.Release("1.99.1", published).cleared(age) == cleared


def test_a_prerelease_pin_takes_the_highest_version_its_registry_lists(
    lift        : ModuleType,
    monkeypatch : MonkeyPatch,
    workdir     : Callable[[dict[str, str]], Path]
):
    """
    Pins that a docs-site pin on a prerelease moves to the highest PEP 440
    version its registry lists past the `latest` dist-tag `bun outdated`
    reports, leaving out a nightly no PEP 440 version covers and a release
    still younger than the `minimumReleaseAge` window, while a pin on a
    stable release keeps what the report gives and a Cargo prerelease pin
    reads no npm registry.
    """
    workdir({"site/bunfig.toml": "[install]\nminimumReleaseAge = 259200\n"})
    old   = (datetime.now(UTC) - timedelta(days=30)).isoformat()
    times = {
        "1.6.4"          : old,
        "2.0.0-alpha.20" : old,
        "2.0.0-alpha.21" : old,
        "2.0.0-alpha.22" : (datetime.now(UTC) - timedelta(hours=2)).isoformat(),
        "3.0.0-dev.1.2"  : old
    }
    monkeypatch.setattr(
        lift,
        "packument",
        lambda name: {"time": times, "versions": dict.fromkeys(times, {})}
    )
    reports = lift.Reports(
        {
            ("bun", "vite", "8.3.0")               : "8.3.4",
            ("bun", "vitepress", "2.0.0-alpha.20") : "1.6.4"
        }
    )

    assert reports.newest(
        lift.Pin(None, "vitepress", "vitepress", "bun", "2.0.0-alpha.20")
    ) == "2.0.0-alpha.21"
    assert reports.newest(lift.Pin(None, "vite", "vite", "bun", "8.3.0")) == "8.3.4"
    assert reports.newest(
        lift.Pin(None, "smallvec", "smallvec", "cargo", "2.0.0-beta.4")
    ) == "2.0.0-beta.4"


def test_carry_copies_every_change_and_untracked_file(
    lift     : ModuleType,
    scratch  : Callable[[Path], Path],
    tmp_path : Path,
    workdir  : Callable[..., Path]
):
    """
    Pins that the clone receives each file the checkout changes from `HEAD`
    and each untracked file git does not ignore, and loses each tracked file
    the checkout deleted, while an ignored file stays behind.
    """
    clone = tmp_path / "clone"
    root  = scratch(
        workdir({".gitignore": "ignored\n", "changed": "old\n", "gone": "x\n"}, "root")
    )
    run(["git", "commit", "-qm", "base"], check=True)
    run(["git", "clone", "-q", str(root), str(clone)], check=True)
    workdir({"changed": "new\n", "fresh/new.txt": "n\n", "ignored": "i\n"}, "root")
    (root / "gone").unlink()

    lift.carry(clone, root)

    assert (clone / "changed").read_text() == "new\n"
    assert (clone / "fresh/new.txt").read_text() == "n\n"
    assert not (clone / "gone").exists()
    assert not (clone / "ignored").exists()


@mark.parametrize(
    ("result", "age"),
    [
        param({"stdout": "7d\n"}, "7d", id = "set"),
        param({"returncode": 1}, "3d", id = "failed"),
        param({"stdout": "\n"}, "3d", id = "empty"),
        param({"returncode": 1}, None, id = "no known cutoff")
    ]
)
def test_cutoff_reads_the_setting_or_the_project_window(
    age     : str | None,
    fp      : FakeProcess,
    lift    : ModuleType,
    result  : dict,
    workdir : Callable[[dict[str, str]], Path]
):
    """
    Pins that the cutoff comes from mise's settings or the project window
    when the command gives no value, read once across tools.
    """
    config = '[settings]\nminimum_release_age = "3d"\n' if age else ""
    workdir({".mise/config.toml": config})
    fp.register(CUTOFF, **result)

    if age is None:
        with raises(SystemExit, match="minimum_release_age"):
            lift.cutoff()
        return
    assert (lift.cutoff(), lift.cutoff()) == (age, age)


@mark.parametrize(
    ("spec", "age", "asked"),
    [
        param('rust = "1.99.0"\n', timedelta(hours=24), 1, id = "setting"),
        param(
            'rust = { version = "1.99.0", minimum_release_age = "7d" }\n',
            timedelta(days=7),
            0,
            id = "tool option"
        )
    ]
)
def test_held_lists_each_stable_release_newer_than_the_report(
    age     : timedelta,
    asked   : int,
    fp      : FakeProcess,
    lift    : ModuleType,
    spec    : str,
    workdir : Callable[[dict[str, str]], Path]
):
    """
    Pins that a tool holds back each stable release newer than the one its
    report gives, read with the cutoff off and clearing at its publication
    plus the tool's own cutoff where its spec sets one and the setting
    otherwise, and that an older release, a prerelease, and a nightly stay
    out.
    """
    workdir({".mise/config.toml": f"[tools]\n{spec}"})
    listed = [
        {"created_at": "2026-09-01T00:00:00Z", "version": "1.99.0"},
        {"created_at": "2026-10-01T00:00:00Z", "version": "1.99.1"},
        {"created_at": "2026-10-01T00:00:00Z", "version": "2.0.0-beta.1"},
        {"created_at": "2026-10-01T00:00:00Z", "version": "nightly-2026-10-01"},
        {"version": "1.99.2"}
    ]
    fp.register(REMOTE, stdout=dumps(listed))
    fp.register(CUTOFF, occurrences=asked, stdout="24h")

    tool = pin(
        lift    = lift,
        name    = "rust",
        source  = "mise",
        written = "1.98.1"
    )

    assert tool.held(lift.Reports({("mise", "rust", "1.98.1"): "1.99.0"})) == [
        lift.Held(WHEN + age, "rust", "1.99.1"),
        lift.Held(None, "rust", "1.99.2")
    ]
    assert fp.call_count(CUTOFF) == asked


def test_clearing_matches_a_python_package_across_its_spellings(lift: ModuleType):
    """
    Pins that a pip alert on `PyYAML` clears for a pin written `pyyaml`,
    since PyPI reads both as one name.
    """
    alert = {
        "number"                 : 3,
        "dependency"             : {"package": {"ecosystem": "pip", "name": "PyYAML"}},
        "security_vulnerability" : {"first_patched_version": {"identifier": "6.0.2"}}
    }
    lifted = row(
        current = "6.0.1",
        lift    = lift,
        name    = "pyyaml",
        newest  = "6.0.3",
        pins    = (pin(
            lift    = lift,
            name    = "pyyaml",
            source  = "uv",
            written = "6.0.1"
        ),)
    )

    assert lifted.clearing([alert]).alerts == (3,)


@mark.parametrize(
    ("source", "files", "newest"),
    [
        param(
            "bun",
            {"site/bunfig.toml": "[install]\nminimumReleaseAge = 259200\n"},
            "1.2.0",
            id = "bun"
        ),
        param(
            "uv",
            {"crate/pyproject.toml": '[tool.uv]\nexclude-newer = "3 days"\n'},
            "1.2.0",
            id = "uv"
        )
    ]
)
def test_held_lists_each_release_younger_than_the_manager_window(
    files       : dict[str, str],
    lift        : ModuleType,
    monkeypatch : MonkeyPatch,
    newest      : str,
    source      : str,
    workdir     : Callable[[dict[str, str]], Path]
):
    """
    Pins that a `bun` or `uv` pin holds back each stable release newer than
    the one its report gives that is younger than the window its manager's
    setting names, clearing at its publication plus that window, and that
    a release the window has cleared, a prerelease, and an older release
    stay out.
    """
    workdir(files)
    now   = datetime.now(UTC)
    when  = lambda days: (now - timedelta(days=days)).isoformat()
    times = {
        "1.1.0"      : when(30),
        "1.2.0"      : when(10),
        "1.3.0"      : when(1),
        "1.4.0"      : when(5),
        "2.0.0-rc.1" : when(1)
    }
    monkeypatch.setattr(
        lift,
        "packument",
        lambda name: {
            "time"     : {"created": when(90), "modified": when(0), **times},
            "versions" : dict.fromkeys(times, {})
        }
    )
    monkeypatch.setattr(
        lift,
        "fetched",
        lambda url: {
            "releases": {
                version: [{
                    "upload_time_iso_8601": time
                }] for version, time in times.items()
            } | {"1.5.0": []}
        }
    )

    held = pin(
        lift    = lift,
        name    = "toml",
        source  = source,
        written = "1.1.0"
    ).held(
        lift.Reports({(source, "toml", "1.1.0"): newest})
    )

    assert held == [lift.Held(
        lift.stamp(times["1.3.0"]) + timedelta(days=3),
        "toml",
        "1.3.0"
    )]


def test_clearing_names_each_alert_the_newest_release_patches(lift: ModuleType):
    """
    Pins that a row carries an open alert on one of its packages whose first
    patched version is the newest release or one before it, and none on
    another package, on a patch the release falls short of, or with no patch
    at all.
    """
    def alert(name: str, number: int, patched: str | None) -> dict:
        """
        Builds the fields of an npm alert `lock:lift` reads.
        """
        return {
            "number"                 : number,
            "dependency"             : {"package": {"ecosystem": "npm", "name": name}},
            "security_vulnerability" : {
                "first_patched_version": patched and {"identifier": patched}
            }
        }

    pins = (pin(
        lift    = lift,
        name    = "vite",
        source  = "bun",
        written = "8.3.0"
    ),)
    lifted = row(
        current = "8.3.0",
        lift    = lift,
        name    = "vite",
        newest  = "8.3.4",
        pins    = pins
    )
    alerts = [
        alert("vite", 1, "8.3.2"),
        alert("vite", 2, "9.0.0"),
        alert("vue", 3, "1.0.0"),
        alert("vite", 4, None),
        alert("vite", 5, "8.3.4")
    ]

    assert lifted.clearing(alerts).alerts == (1, 5)


def test_held_lists_each_action_release_younger_than_the_window(
    fp   : FakeProcess,
    lift : ModuleType
):
    """
    Pins that an action holds back each release younger than `pinact`'s
    window that is above the newest release the window has cleared, beside
    the time it clears, and nothing older.
    """
    stamp = (datetime.now(UTC) - timedelta(days=2)).strftime("%Y-%m-%dT%H:%M:%SZ")
    fp.register(
        ["gh", "api", "--paginate", "--slurp", "repos/owner/held/releases"],
        stdout = dumps(
            [[
                {
                    "draft"        : False,
                    "prerelease"   : False,
                    "published_at" : stamp,
                    "tag_name"     : "v3.0.0"
                },
                {
                    "draft"        : False,
                    "prerelease"   : False,
                    "published_at" : stamp,
                    "tag_name"     : "v1.5.0"
                },
                {
                    "draft"        : False,
                    "prerelease"   : False,
                    "published_at" : "2026-10-01T00:00:00Z",
                    "tag_name"     : "v2.0.0"
                }
            ]]
        )
    )
    action = pin(
        lift    = lift,
        name    = "owner/held",
        source  = "action",
        written = OLD
    )

    assert [(each.name, each.version) for each in action.held(lift.Reports({}))] == [
        ("owner/held", "v3.0.0")
    ]


def test_held_lists_each_young_prerelease_newer_than_a_prerelease_pin(
    lift        : ModuleType,
    monkeypatch : MonkeyPatch,
    workdir     : Callable[[dict[str, str]], Path]
):
    """
    Pins that a docs-site pin standing on a prerelease holds back each newer
    prerelease still younger than the `minimumReleaseAge` window, clearing
    at its publication plus that window, and lists no release its registry
    unpublished.
    """
    workdir({"site/bunfig.toml": "[install]\nminimumReleaseAge = 259200\n"})
    now   = datetime.now(UTC)
    times = {
        "2.0.0-alpha.21" : (now - timedelta(days=30)).isoformat(),
        "2.0.0-alpha.22" : (now - timedelta(hours=2)).isoformat()
    }
    monkeypatch.setattr(
        lift,
        "packument",
        lambda name: {
            "time"     : times | {"2.0.0-alpha.23": now.isoformat()},
            "versions" : dict.fromkeys(times, {})
        }
    )

    held = pin(
        lift    = lift,
        name    = "vitepress",
        source  = "bun",
        written = "2.0.0-alpha.21"
    ).held(
        lift.Reports({})
    )

    assert held == [lift.Held(
        lift.stamp(times["2.0.0-alpha.22"]) + timedelta(days=3),
        "vitepress",
        "2.0.0-alpha.22"
    )]


@mark.parametrize("source", ["bun", "uv"])
def test_table_lists_the_held_releases_of_a_bun_or_uv_pin(
    lift        : ModuleType,
    monkeypatch : MonkeyPatch,
    source      : str
):
    """
    Pins that the held table reads the window of a `bun` or `uv` pin beside
    those of mise and Cargo.
    """
    trailing = pin(
        lift    = lift,
        name    = "toml",
        source  = source,
        written = "1.1.0"
    )
    waiting = [lift.Held(None, "toml", "1.2.0")]
    monkeypatch.setattr(lift, "pins", lambda: [trailing])
    monkeypatch.setattr(lift.Pin, "held", lambda holder, reports: waiting)
    monkeypatch.setattr(lift.Reports, "read", lambda scripts: lift.Reports({}))

    assert lift.table() == ([], waiting)


def test_held_lists_nothing_at_the_newest_stable_release(
    fp   : FakeProcess,
    lift : ModuleType
):
    """
    Pins that a tool whose report gives its newest stable release holds
    nothing back, newer prereleases included, and never asks mise for the
    cutoff.
    """
    listed = [
        {"created_at": "2026-10-01T00:00:00Z", "version": "1.99.1"},
        {"created_at": "2026-10-01T00:00:00Z", "version": "2.0.0-beta.1"}
    ]
    fp.register(REMOTE, stdout=dumps(listed))

    tool = pin(
        lift    = lift,
        name    = "rust",
        source  = "mise",
        written = "1.99.1"
    )

    assert tool.held(lift.Reports({})) == []


def test_held_lists_nothing_for_a_task_script_pin(
    lift        : ModuleType,
    monkeypatch : MonkeyPatch,
    workdir     : Callable[[dict[str, str]], Path]
):
    """
    Pins that a `uv` pin written in a task script holds nothing back, since
    the script's block carries no window, though the registry lists a newer
    release published a day ago.
    """
    workdir({"crate/pyproject.toml": '[tool.uv]\nexclude-newer = "3 days"\n'})
    stamped = (datetime.now(UTC) - timedelta(days=1)).isoformat()
    monkeypatch.setattr(
        lift,
        "fetched",
        lambda url: {"releases": {"1.2.0": [{"upload_time_iso_8601": stamped}]}}
    )
    script = pin(
        lift    = lift,
        name    = "toml",
        path    = ".mise/tasks/lock/lift.py",
        source  = "uv",
        written = "1.1.0"
    )

    assert script.held(lift.Reports({})) == []


@mark.parametrize(
    ("source", "config", "withheld", "held"),
    [
        param(
            "cargo",
            '[registry]\nglobal-min-publish-age = "24 hours"\n',
            {("cargo", "clap", "4.6.7"): "4.6.8"},
            [("4.6.8", WHEN + timedelta(hours=24))],
            id = "held"
        ),
        param(
            "cargo",
            "[registry]\n",
            {("cargo", "clap", "4.6.7"): "4.6.8"},
            [("4.6.8", None)],
            id = "unset"
        ),
        param("cargo", "", {}, [], id = "clear"),
        param("npm", "", {("cargo", "clap", "4.6.7"): "4.6.8"}, [], id = "other source")
    ]
)
def test_held_lists_the_crate_release_cargo_holds_back(
    config   : str,
    held     : list[tuple],
    lift     : ModuleType,
    released : list[tuple],
    source   : str,
    withheld : dict,
    workdir  : Callable[[dict[str, str]], Path]
):
    """
    Pins that a crate holds back the release Cargo's report names as younger
    than `global-min-publish-age`, clearing at its crates.io publication
    plus the age `.cargo/config.toml` sets or at no known time where it sets
    none, and that a crate the report leaves unheld and a pin no cooldown
    covers hold nothing back.
    """
    workdir({".cargo/config.toml": config})
    crate = pin(
        lift    = lift,
        name    = "clap",
        source  = source,
        written = "4.6.7"
    )

    assert crate.held(lift.Reports({}, withheld)) == [
        lift.Held(clears, "clap", version) for version, clears in held
    ]
    assert released == [("clap", version) for version, _ in held]


def test_held_lists_nothing_where_the_manager_sets_no_window(
    lift        : ModuleType,
    monkeypatch : MonkeyPatch,
    workdir     : Callable[[dict[str, str]], Path]
):
    """
    Pins that a `uv` pin holds nothing back where `crate/pyproject.toml`
    sets no `exclude-newer`, though the registry lists a newer release
    published a day ago.
    """
    workdir({"crate/pyproject.toml": '[project]\nname = "crate"\n'})
    stamped = (datetime.now(UTC) - timedelta(days=1)).isoformat()
    monkeypatch.setattr(
        lift,
        "fetched",
        lambda url: {"releases": {"1.2.0": [{"upload_time_iso_8601": stamped}]}}
    )

    held = pin(
        lift    = lift,
        name    = "toml",
        source  = "uv",
        written = "1.1.0"
    ).held(
        lift.Reports({})
    )

    assert held == []


@mark.parametrize(
    ("current", "newest", "major"),
    [
        param("0.33.1", "0.34.0", True, id = "zero major"),
        param("2026.7.0", "2026.9.0", False, id = "calendar"),
        param("0.0.5", "0.0.17", True, id = "patch leads"),
        param("1.20.0", "2.0.0", True, id = "major"),
        param("v5.0.1", "v5.1.2", False, id = "tag"),
        param("3.14.6", "3.15.0", False, id = "minor")
    ]
)
def test_major_reads_the_left_most_non_zero_part(
    current : str,
    lift    : ModuleType,
    major   : bool,
    newest  : str
):
    """
    Asserts that a lift is major exactly where it changes the left-most
    non-zero part of the version.
    """
    assert row(
        current = current,
        lift    = lift,
        name    = "tool",
        newest  = newest
    ).major is major


def test_isolated_drops_what_the_checkout_set(
    fp          : FakeProcess,
    lift        : ModuleType,
    monkeypatch : MonkeyPatch,
    tree        : Path
):
    """
    Pins that a clone's commands run without the variables the checkout's
    mise config and task runner set and without each `PATH` entry inside
    the checkout, trusting the clone's config and naming the repository
    `gh` reads.
    """
    given = {
        "HOME"              : "/home",
        "MISE_JOBS"         : "4",
        "MISE_PROJECT_ROOT" : str(tree),
        "MISE_TASK_NAME"    : "lock:lift",
        "PATH"              : f"{tree}/.mise/bin:/usr/bin",
        "PROBE"             : "on",
        "VIRTUAL_ENV"       : f"{tree}/crate/.venv"
    }
    for name, value in given.items():
        monkeypatch.setenv(name, value)
    fp.register(NAMED, stdout="Jybbs/prose\n")

    environment = lift.isolated(Path("/clone"), tree)

    assert {name: environment.get(name) for name in [*given, "GH_REPO"]} == {
        "GH_REPO"           : "Jybbs/prose",
        "HOME"              : "/home",
        "MISE_JOBS"         : "4",
        "MISE_PROJECT_ROOT" : None,
        "MISE_TASK_NAME"    : None,
        "PATH"              : "/usr/bin",
        "PROBE"             : None,
        "VIRTUAL_ENV"       : None
    }
    assert environment["MISE_TRUSTED_CONFIG_PATHS"] == "/clone"


@mark.parametrize(
    "held",
    [
        param([], id = "none held"),
        param([("rust", "1.99.1")], id = "held")
    ]
)
def test_main_lists_the_held_releases_apart_from_the_lifts(
    capsys      : CaptureFixture[str],
    held        : list[tuple[str, str]],
    lift        : ModuleType,
    monkeypatch : MonkeyPatch
):
    """
    Pins that the releases the cutoff holds back print in a table of their
    own below the lifts, and that nothing follows the lifts where none is
    held.
    """
    waiting = [lift.Held(WHEN, name, version) for name, version in held]
    monkeypatch.setattr(lift, "table", lambda: ([], waiting))
    monkeypatch.setattr("sys.argv", ["lift"])

    lift.main()

    tail = f"\n{lift.waiting(waiting)}\n" if waiting else ""
    assert capsys.readouterr().out == f"{lift.rendered([], WHEN)}\n{tail}"


def test_isolated_names_no_repository_gh_cannot_resolve(
    fp          : FakeProcess,
    lift        : ModuleType,
    monkeypatch : MonkeyPatch,
    tree        : Path
):
    """
    Pins that a checkout whose remote `gh` cannot read passes no `GH_REPO`
    on to the clone, leaving its own unset.
    """
    monkeypatch.delenv("GH_REPO", raising=False)
    fp.register(NAMED, returncode=1)

    assert "GH_REPO" not in lift.isolated(Path("/clone"), tree)


@mark.usefixtures("logs")
@mark.parametrize(
    ("breaking", "flags", "written", "outcome"),
    [
        param(
            {"serde"},
            ["--write"],
            [],
            raises(SystemExit, match=STOPPED),
            id = "failure remains"
        ),
        param(
            {"ruff"},
            ["--write"],
            ["serde", "typescript"],
            nullcontext(),
            id = "one hold"
        ),
        param(
            {"ruff", "typescript"},
            ["--write"],
            ["serde"],
            nullcontext(),
            id = "every major lift held"
        ),
        param(set(), [], [], nullcontext(), id = "no write")
    ]
)
def test_main_writes_what_the_trial_settles_on(
    flags       : list[str],
    lift        : ModuleType,
    monkeypatch : MonkeyPatch,
    outcome     : AbstractContextManager,
    written     : list[str]
):
    """
    Pins that `--try --write` writes every lift but a given hold and the
    holds the trial settles on, and that nothing is written where the
    failure remains with every major lift held back or where `--write` is
    not given.
    """
    wrote = []
    monkeypatch.setattr(
        lift,
        "table",
        lambda: (lifting(lift, ["ruff", "serde", "typescript", "vite"]), [])
    )
    monkeypatch.setattr(
        lift,
        "write",
        lambda lifts: wrote.extend(each.name for each in lifts)
    )
    monkeypatch.setattr("sys.argv", ["lift", "--try", "--hold", "vite", *flags])

    with outcome:
        lift.main()

    assert wrote == written


def test_main_exits_2_on_a_hold_the_table_omits(
    capsys      : CaptureFixture[str],
    lift        : ModuleType,
    monkeypatch : MonkeyPatch
):
    """
    Pins that a `--hold` naming no row of the table exits 2 once the table
    prints, before any trial or write.
    """
    argv = ["lift", "--try", "--write", "--hold", "vite", "--hold", "nope"]
    ran  = []
    monkeypatch.setattr(lift, "table", lambda: (lifting(lift, ["vite"]), []))
    monkeypatch.setattr(lift, "tried", lambda *args: ran.append("tried"))
    monkeypatch.setattr(lift, "write", lambda *args: ran.append("write"))
    monkeypatch.setattr("sys.argv", argv)

    with raises(SystemExit) as stopped:
        lift.main()

    printed = capsys.readouterr()
    assert (stopped.value.code, ran) == (2, [])
    assert "`vite`" in printed.out
    assert "--hold names pins the table omits: nope" in printed.err


@mark.parametrize(
    ("later", "days"),
    [
        param("hk", 1, id = "hk published later"),
        param("cargo:hk", 1, id = "cargo published later"),
        param("cargo:hk", 2, id = "settings lookup fails"),
        param("cargo:hk", None, id = "unknown publication date")
    ]
)
def test_of_waits_for_both_publications_of_a_split_tool(
    days    : int | None,
    fp      : FakeProcess,
    later   : str,
    lift    : ModuleType,
    workdir : Callable[[dict[str, str]], Path]
):
    """
    Pins that a release available on one platform stays out of the lifts
    until three days after its publication on the other platform.
    """
    workdir(
        {
            ".mise/config.toml": (
                '[settings]\nminimum_release_age = "3d"\n'
                '[tools]\nhk = "2.19.0"\n"cargo:hk" = "2.19.0"\n'
            )
        }
    )
    tools = lift.mise_pins()
    now   = datetime.now(UTC)
    fp.register(CUTOFF, returncode=1)
    for tool in tools:
        age       = days if tool.package == later else 4
        published = (now - timedelta(days=age)).isoformat() if age else None
        fp.register(
            [*REMOTE[:-1], tool.package],
            stdout = dumps([{"version": "2.20.0", "created_at": published}])
        )
    earlier = next(tool for tool in tools if tool.package != later)

    assert lift.Lift.of("hk", tools, lift.Reports({earlier.reported: "2.20.0"})) is None


def test_of_lifts_every_home_of_a_row_to_its_newest_release(
    lift     : ModuleType,
    released : list[tuple]
):
    """
    Pins that a row's newest release comes from the report covering its
    sourced pin, that its time is looked up for that pin, and that each home
    moves to the newest release as it writes it, the badge taking its first
    two components.
    """
    pins = [
        pin(
            keys    = ("tools", "rust"),
            lift    = lift,
            name    = "rust",
            path    = "config",
            source  = "mise",
            written = "1.98.1"
        ),
        pin(
            keys    = ("rust-version",),
            lift    = lift,
            name    = "rust",
            path    = "Cargo.toml",
            source  = "",
            written = "1.98.1"
        ),
        pin(
            lift    = lift,
            name    = "rust",
            parts   = 2,
            path    = "README.md",
            pattern = "x",
            source  = "",
            written = "1.98"
        )
    ]

    lifted = lift.Lift.of(
        "rust",
        pins,
        lift.Reports({("mise", "rust", "1.98.1"): "1.99.0"})
    )

    assert (
        lifted.current, lifted.newest, lifted.published
    ) == ("1.98.1", "1.99.0", WHEN)
    assert lifted.targets == {"1.98": "1.99", "1.98.1": "1.99.0"}
    assert released == [("rust", "1.99.0")]


def test_of_looks_up_a_pin_no_report_covers(lift: ModuleType, monkeypatch: MonkeyPatch):
    """
    Pins that an `overrides` entry naming no declared package takes the npm
    registry's `latest` tag and its time.
    """
    document = {
        "dist-tags" : {"latest": "4.5.0"},
        "time"      : {"4.5.0": "2026-10-01T00:00:00.000Z"}
    }
    monkeypatch.setattr(lift, "packument", lambda name: document)

    lifted = lift.Lift.of(
        "shiki",
        [pin(
            lift    = lift,
            name    = "shiki",
            source  = "npm",
            written = "4.4.3"
        )],
        lift.Reports({})
    )

    assert (lifted.newest, lifted.published) == ("4.5.0", WHEN)


def test_of_returns_a_row_only_behind_the_newest_release(
    lift     : ModuleType,
    released : list[tuple]
):
    """
    Pins that a pin its report omits stands at its newest release and takes
    no row, whereas one its report names a newer release for takes one.
    """
    pinned = [pin(
        lift    = lift,
        name    = "serde",
        source  = "cargo",
        written = "1.0.229"
    )]
    behind = lift.Reports({("cargo", "serde", "1.0.229"): "1.0.230"})

    assert lift.Lift.of("serde", pinned, lift.Reports({})) is None
    assert lift.Lift.of("serde", pinned, behind).newest == "1.0.230"


@mark.parametrize(
    ("text", "home", "old", "new", "written"),
    [
        param(
            'ruff_python_ast = "=0.0.5"\nruff_text_size  = "=0.0.5"\n',
            {"keys": ("ruff_python_ast",)},
            "0.0.5",
            "0.0.17",
            'ruff_python_ast = "=0.0.17"\nruff_text_size  = "=0.0.5"\n',
            id = "operator"
        ),
        param(
            '[tools]\nrust = { version = "1.98.1", profile = "minimal" }\n',
            {"keys": ("tools", "rust")},
            "1.98.1",
            "1.99.0",
            '[tools]\nrust = { version = "1.99.0", profile = "minimal" }\n',
            id = "table"
        ),
        param(
            '  "vite"  : "8.3.0"\n  "vitest" : "8.3.0"\n',
            {"pattern": r'"vite"\s*:\s*"[^"]*"'},
            "8.3.0",
            "8.3.4",
            '  "vite"  : "8.3.4"\n  "vitest" : "8.3.0"\n',
            id = "pattern"
        ),
        param(
            "![1.98+](badge/1.98+) and 11.98\n",
            {"pattern": r"(?m)^.*$"},
            "1.98",
            "1.99",
            "![1.99+](badge/1.99+) and 11.98\n",
            id = "bounded"
        )
    ]
)
def test_rewrite_moves_the_pin_alone(
    home    : dict,
    lift    : ModuleType,
    new     : str,
    old     : str,
    text    : str,
    written : str
):
    """
    Pins that a home moves its own pin and keeps every other byte, an
    operator ahead of the version and a neighbor's aligned layout included,
    and that a pattern home moves only a version standing apart from other
    digits.
    """
    assert lift.Home("file", **home).rewrite(new, old, text) == written


def test_of_stops_where_the_homes_of_a_row_disagree(lift: ModuleType):
    """
    Pins that two sourced homes of one row written at different versions
    stop the task naming both.
    """
    pins = [
        pin(
            keys    = ("tools",),
            lift    = lift,
            name    = "insta",
            path    = "config",
            source  = "mise",
            written = "1.48.0"
        ),
        pin(
            lift    = lift,
            name    = "insta",
            source  = "cargo",
            written = "1.47.0"
        )
    ]

    with raises(SystemExit) as stopped:
        lift.Lift.of("insta", pins, lift.Reports({}))

    assert stopped.value.code == (
        "the homes of insta disagree: a lockfile at 1.47.0, config at 1.48.0"
    )


def test_output_keeps_warnings_out_of_json(fp: FakeProcess, lift: ModuleType):
    """
    A global tool warning leaves the JSON report readable.
    """
    command = ["mise", "outdated", "--bump", "--json"]
    fp.register(command, stderr="mise WARN  No release found\n", stdout="{}\n")

    assert lift.output(*command) == "{}\n"


def test_output_stops_with_everything_a_failing_command_printed(
    fp   : FakeProcess,
    lift : ModuleType
):
    """
    Pins that a command exiting nonzero stops the task with the command, its
    exit status, and everything it printed.
    """
    fp.register(
        ["cargo", "update"],
        returncode = 101,
        stdout     = "error: no matching package\n"
    )

    with raises(SystemExit) as stopped:
        lift.output("cargo", "update")

    assert stopped.value.code == (
        "cargo update exited 101:\nerror: no matching package\n"
    )


@mark.parametrize(
    ("names", "breaking", "attempts", "settled"),
    [
        param(["ruff", "serde", "uv"], {"uv"}, [EVERY], {"uv"}, id = "given hold"),
        param(
            ["ruff", "serde", "typescript", "uv"],
            {"ruff"},
            [EVERY, MAJORS, "holding-back-ruff"],
            {"ruff", "uv"},
            id = "first major"
        ),
        param(
            ["ruff", "serde", "typescript", "uv"],
            {"typescript", "uv"},
            [EVERY, MAJORS, "holding-back-ruff", "holding-back-typescript"],
            {"typescript", "uv"},
            id = "later major beside a given hold"
        ),
        param(
            ["ruff", "serde", "typescript", "uv"],
            {"ruff", "typescript"},
            [EVERY, MAJORS, "holding-back-ruff", "holding-back-typescript"],
            {"ruff", "typescript", "uv"},
            id = "two majors"
        ),
        param(
            ["ruff", "serde", "uv"],
            {"ruff", "uv"},
            [EVERY, "holding-back-ruff"],
            {"ruff", "uv"},
            id = "lone major"
        )
    ]
)
def test_tried_finds_the_hold_a_major_lift_needs(
    attempts : list[str],
    lift     : ModuleType,
    logs     : list[Path],
    names    : list[str],
    settled  : set[str]
):
    """
    Pins that where holding every major lift back passes, each major lift is
    held back in turn, skipping a minor lift and a given hold. The first of
    those attempts to pass gives the holds, every major lift stays held back
    where none does, and a lone major lift takes a single attempt holding it
    back. Every attempt carries a given hold.
    """
    assert lift.tried({"uv"}, lifting(lift, names)) == settled
    assert [log.stem for log in logs] == attempts


def test_packument_escapes_a_scoped_package(lift: ModuleType, monkeypatch: MonkeyPatch):
    """
    Pins that a scoped npm package's `/` is escaped in the registry path
    while its `@` stays.
    """
    monkeypatch.setattr(lift, "fetched", lambda url: url)

    assert lift.packument(
        "@iconify-json/logos"
    ) == "https://registry.npmjs.org/@iconify-json%2Flogos"


def test_pins_reads_every_home(fp: FakeProcess, lift: ModuleType, tree: Path):
    """
    Pins every pin read from a tree holding one home of each kind, naming
    a mise tool without its backend and owner, a `ruff_*` crate under
    `ruff`, an override no package declares as the npm registry's, the
    build requirement as PyPI's, an unpinned group requirement at its locked
    version, and an exact PEP 723 requirement, while the `min_version`
    floor, a profile table, a local action, an inexact requirement, and the
    Python badge stay out.
    """
    fp.register(SCRIPTS, stdout=".mise/tasks/repo/audit.py\n")

    read  = lift.pins()
    found = {
        (
            each.name, each.package, each.source, each.written,
            each.home and each.home.path
        )
        for each in read
    }

    assert found == {
        ("actions/cache", "actions/cache", "action", OLD, ".github/workflows/ci.yml"),
        ("insta", "aqua:mitsuhiko/insta", "mise", "1.48.0", ".mise/config.toml"),
        ("insta", "insta", "cargo", "1.48.0", "crate/Cargo.toml"),
        ("maturin", "maturin", "", "1.15.0", ".github/actions/wheel/action.yml"),
        ("maturin", "maturin", "mise", "1.15.0", ".mise/config.toml"),
        ("maturin", "maturin", "pypi", "1.15.0", "crate/pyproject.toml"),
        ("pytest", "pytest", "uv", "9.1.1", None),
        ("pyyaml", "PyYAML", "uv", "6.0.3", ".mise/tasks/repo/audit.py"),
        ("ruff", "ruff", "", "0.15.22", "crate/Cargo.toml"),
        ("ruff", "ruff", "mise", "0.15.22", ".mise/config.toml"),
        ("ruff", "ruff_python_ast", "cargo", "0.0.5", "Cargo.toml"),
        ("ruff", "ruff_text_size", "cargo", "0.0.5", "Cargo.toml"),
        ("rust", "rust", "", "1.98", ".github/README.md"),
        ("rust", "rust", "", "1.98.1", "Cargo.toml"),
        ("rust", "rust", "mise", "1.98.1", ".mise/config.toml"),
        ("serde", "serde", "cargo", "1.0.229", "Cargo.toml"),
        ("shiki", "shiki", "npm", "4.4.3", "site/package.json"),
        ("tomli", "tomli", "uv", "2.2.1", "crate/pyproject.toml"),
        ("vite", "vite", "bun", "8.3.0", "site/package.json"),
        ("wasm-bindgen", "wasm-bindgen", "cargo", "0.2.128", "crate/Cargo.toml"),
        ("wrangler", "wrangler", "npm", "4.137.0", ".github/actions/wheel/action.yml")
    }
    assert {each.package for each in read if each.anchored} == {"actions/cache"}


def test_published_commit_reads_the_archive_cargo_uploaded(
    lift        : ModuleType,
    monkeypatch : MonkeyPatch
):
    """
    Pins that a crate's commit is the `sha1` cargo records in
    `.cargo_vcs_info.json` inside the archive crates.io serves.
    """
    archive = BytesIO()
    with tar_open(fileobj=archive, mode="w:gz") as tar:
        recorded  = dumps({"git": {"sha1": NEW}}).encode()
        info      = TarInfo("ruff_text_size-0.0.17/.cargo_vcs_info.json")
        info.size = len(recorded)
        tar.addfile(info, BytesIO(recorded))
    monkeypatch.setattr(lift, "downloaded", lambda url: archive.getvalue())

    assert lift.published_commit("ruff_text_size", "0.0.17") == NEW


def test_release_reads_the_newest_cleared_tag_and_time(
    fp   : FakeProcess,
    lift : ModuleType
):
    """
    Pins that an action's release is the newest published one `pinact`'s
    window has cleared, skipping a draft, a prerelease, and a release
    younger than the window.
    """
    def entry(tag: str, when: datetime, **flags: bool) -> dict:
        return {
            "draft"        : False,
            "prerelease"   : False,
            "published_at" : when.strftime("%Y-%m-%dT%H:%M:%SZ"),
            "tag_name"     : tag,
            **flags
        }

    fp.register(
        ["gh", "api", "--paginate", "--slurp", "repos/owner/action/releases"],
        stdout = dumps(
            [[
                entry("v4.0.0", datetime.now(UTC) - timedelta(days=2)),
                entry("v3.0.0", WHEN + timedelta(days=9), prerelease=True),
                entry("v2.1.0", WHEN + timedelta(days=8), draft=True),
                entry("v2.0.0", WHEN),
                entry("v1.9.0", WHEN + timedelta(days=1)),
                entry("v1.0.0", WHEN - timedelta(days=9))
            ]]
        )
    )

    assert lift.release("owner/action") == lift.Release("v2.0.0", WHEN)
    assert [each.version for each in lift.published("owner/action")] == [
        "v4.0.0", "v2.0.0", "v1.9.0", "v1.0.0"
    ]


@mark.parametrize(
    ("source", "version", "asked"),
    [
        param(
            "cargo",
            "1.1.8+spec-1.1.0",
            [CRATES],
            id = "crate"
        ),
        param("bun", "1.1.8+spec-1.1.0", [], id = "npm at a version"),
        param("npm", None, [], id = "npm newest"),
        param(
            "uv",
            "1.1.8+spec-1.1.0",
            [f"{PYPI}/1.1.8+spec-1.1.0/json"],
            id = "pypi at a version"
        ),
        param("pypi", None, [f"{PYPI}/json"], id = "pypi newest")
    ]
)
def test_released_reads_the_release_from_its_registry(
    asked       : list[str],
    lift        : ModuleType,
    monkeypatch : MonkeyPatch,
    source      : str,
    version     : str | None
):
    """
    Pins that a release comes from the `pubtime` the crates.io sparse index
    lists beside a crate's version, from the npm registry's `time` map for
    an npm package, its `latest` tag standing in for no version, and from
    the earliest file PyPI lists for a Python package, PyPI's newest release
    standing in for no version.
    """
    newest = "1.1.8+spec-1.1.0"
    stamp  = "2026-10-01T00:00:00Z"
    files  = {
        "urls": [
            {"upload_time_iso_8601": "2026-10-02T00:00:00Z"},
            {"upload_time_iso_8601": stamp}
        ]
    }
    documents = {
        f"{PYPI}/1.1.8+spec-1.1.0/json": {"info": {"version": newest}, **files},
        f"{PYPI}/json": {"info": {"version": newest}, **files}
    }
    fetched = []
    lines   = [
        {"pubtime": "2026-09-01T00:00:00Z", "vers": "1.1.6"},
        {"pubtime": stamp, "vers": "1.1.8+spec-1.1.0"}
    ]
    monkeypatch.setattr(
        lift,
        "downloaded",
        lambda url: fetched.append(url) or "\n".join(map(dumps, lines)).encode()
    )
    monkeypatch.setattr(
        lift,
        "fetched",
        lambda url: fetched.append(url) or documents[url]
    )
    monkeypatch.setattr(
        lift,
        "packument",
        lambda name: {"dist-tags": {"latest": newest}, "time": {newest: stamp}}
    )

    found = pin(
        lift    = lift,
        name    = "toml",
        source  = source,
        written = "1.1.6"
    ).released(version)

    assert found == lift.Release(newest, WHEN)
    assert fetched == asked


@mark.parametrize(
    ("crate", "path"),
    [
        param("a", "1/a", id = "one letter"),
        param("ab", "2/ab", id = "two letters"),
        param("fnv", "3/f/fnv", id = "three letters"),
        param("Serde", "se/rd/serde", id = "mixed case")
    ]
)
def test_index_shards_the_sparse_index_path_by_the_name(
    crate : str,
    lift  : ModuleType,
    path  : str
):
    """
    Pins that a crate's sparse-index file sits under the lowercased name,
    sharded by its length and leading letters.
    """
    assert lift.index(crate) == f"https://index.crates.io/{path}"


def test_released_reads_the_time_mise_lists_for_a_tool(
    fp   : FakeProcess,
    lift : ModuleType
):
    """
    Pins that a tool's release time is the `created_at` mise lists beside
    that version with its `minimum_release_age` cutoff off, that a version
    listed without one reports no time, and that one listing serves every
    version read off the tool.
    """
    listed = [
        {"created_at": "2026-10-01T00:00:00.0Z", "version": "1.99.0"},
        {"version": "3.15.0"}
    ]
    fp.register(REMOTE, stdout=dumps(listed))

    tool = pin(
        lift    = lift,
        name    = "rust",
        source  = "mise",
        written = "1.98.1"
    )

    assert tool.released("1.99.0") == lift.Release("1.99.0", WHEN)
    assert tool.released("3.15.0") == lift.Release("3.15.0")
    assert fp.call_count(REMOTE) == 1


def test_released_reports_no_time_for_a_crate_the_index_lists_without_one(
    lift        : ModuleType,
    monkeypatch : MonkeyPatch
):
    """
    Pins that a crate version the sparse index lists with no `pubtime`
    reports no time rather than failing the lookup.
    """
    monkeypatch.setattr(
        lift,
        "downloaded",
        lambda url: dumps({"vers": "1.1.6"}).encode()
    )

    found = pin(
        lift    = lift,
        name    = "toml",
        source  = "cargo",
        written = "1.1.6"
    ).released("1.1.6")

    assert found == lift.Release("1.1.6", None)


@mark.parametrize(
    ("result", "found", "warned"),
    [
        param(
            {"stdout": dumps([[{"number": 1}], [{"number": 2}]])},
            [{"number": 1}, {"number": 2}],
            "",
            id = "pages"
        ),
        param(
            {"returncode": 1, "stderr": "HTTP 403\n"},
            [],
            "Dependabot alerts were not read: HTTP 403\n",
            id = "denied"
        )
    ]
)
def test_alerts_reads_every_page_or_warns(
    fp          : FakeProcess,
    found       : list[dict],
    lift        : ModuleType,
    monkeypatch : MonkeyPatch,
    result      : dict,
    warned      : str
):
    """
    Pins that the open alerts on every page `gh` slurps come back as one
    list, and that an alert listing `gh` cannot read warns and returns
    none rather than stopping the table. The `stderr` the script binds on
    loading is replaced by a buffer, since pytest closes the stream `capsys`
    installs for setup once setup ends.
    """
    monkeypatch.setattr(lift, "stderr", StringIO())
    fp.register(
        [
            "gh", "api", "--paginate",
            "--slurp", "repos/{owner}/{repo}/dependabot/alerts?state=open&per_page=100"
        ],
        **result
    )

    assert lift.alerts() == found
    assert lift.stderr.getvalue() == warned


@mark.parametrize("argv", [["--try"], ["--write"], ["--try", "--write"]])
def test_main_moves_nothing_where_every_lift_is_held(
    argv        : list[str],
    lift        : ModuleType,
    monkeypatch : MonkeyPatch
):
    """
    Pins that a trial or a write holding back every lift the table lists
    runs no attempt and writes nothing, `mise relock` included.
    """
    ran = []
    monkeypatch.setattr(lift, "table", lambda: (lifting(lift, ["vite"]), []))
    monkeypatch.setattr(lift, "tried", lambda *args: ran.append("tried"))
    monkeypatch.setattr(lift, "write", lambda *args: ran.append("write"))
    monkeypatch.setattr("sys.argv", ["lift", *argv, "--hold", "vite"])

    lift.main()

    assert ran == []


@mark.parametrize(
    ("reported", "tags", "outcome"),
    [
        param({}, {}, None, id = "current"),
        param(
            {("cargo", "ruff-python-ast", "0.0.5"): "0.0.17"},
            {"0.17.0": "ruff_python_ast@0.0.17"},
            None,
            id = "held-by-the-cutoff"
        ),
        param(
            {("cargo", "ruff-python-ast", "0.0.5"): "0.0.17"},
            {"0.16.10": "other"},
            "no ruff release tags ruff_python_ast@0.0.17, the commit 0.0.17 came from",
            id = "untagged"
        )
    ]
)
def test_ruff_takes_no_row_at_its_newest_crate_and_stops_on_an_untagged_one(
    lift        : ModuleType,
    monkeypatch : MonkeyPatch,
    outcome     : str | None,
    reported    : dict,
    tags        : dict[str, str]
):
    """
    Pins that `ruff_*` crates at their newest release take no row, that a
    newest crate whose tag mise's `minimum_release_age` cutoff still holds
    back from the `ruff` tool takes none until it clears, and that a newest
    crate whose commit no ruff release tags stops the task rather than
    writing a release into `[package.metadata.ruff]` that names another
    commit.
    """
    pins = [
        lift.Pin(None, "ruff", "ruff_python_ast", "cargo", "0.0.5"),
        lift.Pin(None, "ruff", "ruff", "", "0.15.22"),
        lift.Pin(None, "ruff", "ruff", "mise", "0.15.22")
    ]
    monkeypatch.setattr(
        lift,
        "published_commit",
        lambda crate, version: f"{crate}@{version}"
    )
    monkeypatch.setattr(lift, "tagged", lambda repo: tags)

    if outcome is None:
        assert lift.Lift.of("ruff", pins, lift.Reports(reported)) is None
    else:
        with raises(SystemExit) as stopped:
            lift.Lift.of("ruff", pins, lift.Reports(reported))
        assert stopped.value.code == outcome


@mark.parametrize(
    ("body", "encoding"),
    [param(compress(b"{}"), "gzip", id = "gzipped"), param(b"{}", None, id = "plain")]
)
def test_downloaded_names_the_task_and_undoes_a_gzip_encoding(
    body        : bytes,
    encoding    : str | None,
    lift        : ModuleType,
    monkeypatch : MonkeyPatch
):
    """
    Pins that every download sends the user agent crates.io asks API clients
    for and offers gzip, decompressing a gzipped body and passing a plain
    one through.
    """
    asked = []

    class Response(BytesIO):
        """
        Stands in for the response `urlopen` returns.
        """

        headers = {"Content-Encoding": encoding} if encoding else {}

    def opened(request: object, timeout: int) -> Response:
        """
        Records the request and returns the stand-in response.
        """
        asked.append((request.full_url, request.get_header("User-agent"), timeout))
        return Response(body)

    monkeypatch.setattr(lift, "urlopen", opened)

    assert lift.fetched("https://example.test/doc") == {}
    assert asked == [("https://example.test/doc", lift.AGENT, 120)]


def test_rendered_pads_every_column_to_one_width(lift: ModuleType):
    """
    Pins the table's header, divider, and rows, each column padded to its
    widest cell, and the sentence printed where nothing trails its newest
    release.
    """
    lifted = [
        row(
            alerts    = (7, 9),
            current   = "0.12.17",
            lift      = lift,
            name      = "uv",
            newest    = "0.13.0",
            published = WHEN - timedelta(days=4)
        ),
        row(
            current   = "3.14.6",
            lift      = lift,
            name      = "python",
            newest    = "3.15.0",
            published = None
        )
    ]

    assert lift.rendered(lifted, WHEN).splitlines() == [
        "| **Pin**  | **Current** | **Newest** | **Major** "
        "| **Days Old** | **Alerts Cleared** |",
        "|----------|-------------|------------|-----------"
        "|--------------|--------------------|",
        "| `uv`     | `0.12.17`   | `0.13.0`   | yes       "
        "| 4            | #7, #9             |",
        "| `python` | `3.14.6`    | `3.15.0`   | no        "
        "|              |                    |"
    ]
    assert lift.rendered([], WHEN) == "Every pin stands at its newest release."


def test_reports_read_the_newest_release_each_manager_prints(
    fp   : FakeProcess,
    lift : ModuleType
):
    """
    Pins the newest release read off each manager's report, meaning bun's
    `Latest` column, the release Cargo updates to or names as available
    with its version's build metadata dropped from the key, every tool
    `mise outdated` lists past its requested version, and uv's `latest`
    annotation, a script's tree included. A release Cargo names beside its
    publication time is held back by `global-min-publish-age`, so the crate
    takes the release Cargo updates to, or none, and the held release is
    listed apart.
    """
    tree     = ["uv", "tree", "--depth", "1", "--outdated"]
    outdated = {
        "bun": {"latest": "1.4.3", "requested": "1.4.2"},
        "cargo:cargo-llvm-lines"    : {"latest": "0.4.48", "requested": "0.4.48"},
        "github:Boshen/cargo-shear" : {"latest": "1.14.1", "requested": "1.14.0"}
    }
    fp.register(
        ["bun", "outdated"],
        stdout = (
            "|---------------------------------------|\n"
            "| Package    | Current | Update | Latest |\n"
            "| vite (dev) | 8.3.0   | 8.3.0  | 8.3.4  |\n"
            "| knip (dev) | 6.45.1  | 6.45.1 | 6.48.0 * |\n"
        )
    )
    fp.register(
        ["cargo", "update", "--dry-run", "--verbose"],
        stdout = (
            "     Locking 0 packages to highest Rust 1.99.0 compatible versions\n"
            "    Updating clap v4.6.7 -> v4.6.8 (available: v5.0.0)\n"
            "    Updating insta v1.48.0 -> v1.49.0\n"
            "   Unchanged toml v1.1.6+spec-1.1.0 (available: v1.1.8+spec-1.1.0)\n"
            "   Unchanged ruff_python_ast v0.0.5 (available: v0.0.17)\n"
            "   Unchanged similar v3.2.0 (available: v3.2.1, requires Rust 1.100)\n"
            "   Unchanged clap_lex v1.1.1 (available: v1.1.2, published 16 hours ago)\n"
            "    Updating log v0.4.3 -> v0.4.4 "
            "(available: v0.4.5, published 9 hours ago)\n"
        )
    )
    fp.register(["mise", "outdated", "--bump", "--json"], stdout=dumps(outdated))
    fp.register(
        [*tree, "--all-groups", "--frozen", "--project", "crate"],
        stdout = "prose-formatter\n├── pytest v9.1.1 (group: test) (latest: v9.2.0)\n"
    )
    fp.register(
        [*tree, "--script", "a.py"],
        stdout = "Resolved 1 package in 5ms\nmarkupsafe v3.0.3 (latest: v3.0.4)\n"
    )

    reports = lift.Reports.read(["a.py"])

    assert reports.withheld == {
        ("cargo", "clap-lex", "1.1.1") : "1.1.2",
        ("cargo", "log", "0.4.3")      : "0.4.5"
    }
    assert reports.releases == {
        ("bun", "knip", "6.45.1")             : "6.48.0",
        ("bun", "vite", "8.3.0")              : "8.3.4",
        ("cargo", "clap", "4.6.7")            : "5.0.0",
        ("cargo", "insta", "1.48.0")          : "1.49.0",
        ("cargo", "log", "0.4.3")             : "0.4.4",
        ("cargo", "ruff-python-ast", "0.0.5") : "0.0.17",
        ("cargo", "similar", "3.2.0")         : "3.2.1",
        ("cargo", "toml", "1.1.6")            : "1.1.8+spec-1.1.0",
        ("mise", "bun", "1.4.2")              : "1.4.3",
        ("mise", "github:boshen/cargo-shear", "1.14.0"): "1.14.1",
        ("uv", "markupsafe", "3.0.3") : "3.0.4",
        ("uv", "pytest", "9.1.1")     : "9.2.0"
    }


def test_ruff_names_the_release_its_newest_crate_was_published_from(
    lift        : ModuleType,
    monkeypatch : MonkeyPatch,
    released    : list[tuple]
):
    """
    Pins that the `ruff` row moves its crates to their newest release, and
    the `ruff` tool and `[package.metadata.ruff]` to the tag on the commit
    that crate was published from, showing the release.
    """
    tags   = {"0.16.10": "other", "0.17.0": "ruff_python_ast@0.0.17"}
    newest = lift.Reports(
        {
            ("cargo", "ruff-python-ast", "0.0.5") : "0.0.17",
            ("mise", "ruff", "0.15.22")           : "0.17.0"
        }
    )
    pins = [
        lift.Pin(None, "ruff", "ruff_python_ast", "cargo", "0.0.5"),
        lift.Pin(None, "ruff", "ruff", "", "0.15.22"),
        lift.Pin(None, "ruff", "ruff", "mise", "0.15.22")
    ]
    monkeypatch.setattr(
        lift,
        "published_commit",
        lambda crate, version: f"{crate}@{version}"
    )
    monkeypatch.setattr(lift, "tagged", lambda repo: tags)

    lifted = lift.Lift.of("ruff", pins, newest)

    assert (lifted.current, lifted.newest) == ("0.15.22", "0.17.0")
    assert lifted.targets == {"0.0.5": "0.0.17", "0.15.22": "0.17.0"}
    assert released == [("ruff_python_ast", "0.0.17")]


def test_ruff_stops_where_the_tool_and_the_release_disagree(lift: ModuleType):
    """
    Pins that the `ruff` tool and `[package.metadata.ruff]` standing at two
    versions stop the task before the row reads a target for either.
    """
    pins = [
        lift.Pin(None, "ruff", "ruff_python_ast", "cargo", "0.0.5"),
        lift.Pin(None, "ruff", "ruff", "", "0.15.22"),
        lift.Pin(None, "ruff", "ruff", "mise", "0.15.21")
    ]

    with raises(SystemExit, match="the homes of ruff disagree"):
        lift.Lift.of("ruff", pins, lift.Reports({}))


def test_shown_drops_build_metadata_and_cuts_to_its_parts(lift: ModuleType):
    """
    Asserts that a home writes a version without its build metadata, cut to
    the components its `parts` counts.
    """
    assert lift.Home("Cargo.toml").shown("1.1.8+spec-1.1.0") == "1.1.8"
    assert lift.Home("README.md", parts=2).shown("1.99.0") == "1.99"


@mark.parametrize(
    "text",
    [
        param("2026-10-01T00:00:00Z", id = "utc"),
        param("2026-10-01T02:00:00+02:00", id = "offset"),
        param("2026-10-01T00:00:00", id = "no zone")
    ]
)
def test_stamp_reads_every_time_as_utc(lift: ModuleType, text: str):
    """
    Pins that a time naming a zone, an offset, or none reads as the same
    instant in UTC, so the held table's clearing time is the hour it labels.
    """
    assert lift.stamp(text).isoformat() == "2026-10-01T00:00:00+00:00"


@mark.parametrize(
    ("reported", "rows", "read"),
    [
        param(
            {("bun", "vite", "8.3.0"): "8.3.4"},
            [("vite", (7,))],
            True,
            id = "behind"
        ),
        param({}, [], False, id = "current")
    ]
)
def test_table_groups_the_pins_and_reads_alerts_only_for_a_lift(
    lift        : ModuleType,
    monkeypatch : MonkeyPatch,
    read        : bool,
    released    : list[tuple],
    reported    : dict,
    rows        : list[tuple]
):
    """
    Pins that the table holds one row per name whose pins trail their newest
    release, each carrying the open alerts it clears, and that it reads no
    alert where nothing trails, sending each task script to the reports.
    """
    asked  = []
    alerts = [
        {
            "number"                 : 7,
            "dependency"             : {
                "package": {"ecosystem": "npm", "name": "vite"}
            },
            "security_vulnerability" : {
                "first_patched_version": {"identifier": "8.3.1"}
            }
        }
    ]
    found = [
        pin(
            lift    = lift,
            name    = "vite",
            path    = "site/package.json",
            pattern = "x",
            source  = "bun",
            written = "8.3.0"
        ),
        pin(
            lift    = lift,
            name    = "vite",
            path    = "site/package.json",
            pattern = "y",
            source  = "bun",
            written = "8.3.0"
        ),
        pin(
            lift    = lift,
            name    = "pyyaml",
            path    = ".mise/tasks/repo/audit.py",
            pattern = "z",
            source  = "uv",
            written = "6.0.3"
        )
    ]
    monkeypatch.setattr(lift, "pins", lambda: found)
    monkeypatch.setattr(lift.Pin, "held", lambda holder, reports: [])
    monkeypatch.setattr(
        lift.Reports,
        "read",
        lambda scripts: asked.append(scripts) or lift.Reports(reported)
    )
    monkeypatch.setattr(lift, "alerts", lambda: asked.append("alerts") or alerts)

    lifts, held = lift.table()
    assert ([(each.name, each.alerts) for each in lifts], held) == (rows, [])
    assert asked == [[".mise/tasks/repo/audit.py"], *(["alerts"] if read else [])]


@mark.parametrize("active", ["hk", "cargo:hk"])
def test_table_uses_both_platform_windows_for_lifts_and_holds(
    active      : str,
    fp          : FakeProcess,
    lift        : ModuleType,
    monkeypatch : MonkeyPatch,
    workdir     : Callable[[dict[str, str]], Path]
):
    """
    Pins that the newest common release moves both declarations, even when
    the active backend reports a newer version. A release waits for the last
    platform to clear, with no clearance date if one is missing.
    """
    workdir(
        {
            ".mise/config.toml": (
                '[tools]\nhk = "2.19.0"\n'
                '"cargo:hk" = { version = "2.19.0", minimum_release_age = "5d" }\n'
            )
        }
    )
    tools = lift.mise_pins()
    now   = datetime.now(UTC)
    fp.register(CUTOFF, stdout="3d")
    for tool in tools:
        ages = {
            "2.19.1"        : 10,
            "2.19.5"        : 7 if tool.package == active else 6,
            "2.20.0"        : 7 if tool.package == active else 2,
            "2.20.1"        : 1,
            "2.21.0-beta.1" : 1
        }
        if tool.package == active:
            ages["2.20.2"] = 1
        fp.register(
            [*REMOTE[:-1], tool.package],
            stdout = dumps(
                [
                    {
                        "version"    : version,
                        "created_at" : (now - timedelta(days=age)).isoformat()
                    }
                    for version, age in ages.items()
                ]
            )
        )
    reports = lift.Reports({("mise", active, "2.19.0"): "2.20.0"})
    monkeypatch.setattr(lift, "pins", lambda: tools)
    monkeypatch.setattr(lift, "alerts", lambda: [])
    monkeypatch.setattr(lift.Reports, "read", lambda scripts: reports)

    lifts, held = lift.table()

    assert [(each.newest, each.published) for each in lifts] == [
        ("2.19.5", now - timedelta(days=6))
    ]
    assert held == [
        lift.Held(now + timedelta(days=3 if active == "hk" else 1), "hk", "2.20.0"),
        lift.Held(now + timedelta(days=4), "hk", "2.20.1"),
        lift.Held(None, "hk", "2.20.2")
    ]
    for command in [*TOOLS, SYNC]:
        fp.register(command)
    lift.write(lifts)
    assert lift.agreed("hk", lift.mise_pins()) == "2.19.5"


def test_table_holds_back_each_tool_past_the_newest_its_report_gives(
    lift        : ModuleType,
    monkeypatch : MonkeyPatch,
    released    : list[tuple]
):
    """
    Pins that the table asks each tool and each crate, once for every home
    of one release, for the releases its cooldown holds back past the newest
    release its report gives, or past its written version where the report
    omits it, and lists them by name and then by version, leaving out a pin
    no cooldown covers.
    """
    asked = []
    found = [
        pin(
            keys    = ("tools", "zizmor"),
            lift    = lift,
            name    = "zizmor",
            path    = ".mise/config.toml",
            source  = "mise",
            written = "1.31.0"
        ),
        pin(
            keys    = ("tools", "rust"),
            lift    = lift,
            name    = "rust",
            path    = ".mise/config.toml",
            source  = "mise",
            written = "1.98.1"
        ),
        *(
            pin(
                keys    = ("dependencies", "clap"),
                lift    = lift,
                name    = "clap",
                path    = path,
                source  = "cargo",
                written = "4.6.7"
            )
            for path in ["corpus/Cargo.toml", "crate/Cargo.toml"]
        ),
        pin(
            lift    = lift,
            name    = "vite",
            source  = "npm",
            written = "8.3.0"
        )
    ]
    holding = {
        "clap"   : [("clap", "4.6.8")],
        "rust"   : [("rust", "1.99.10"), ("rust", "1.99.2")],
        "zizmor" : [("zizmor", "1.32.0")]
    }

    def held(holder: object, reports: object) -> list:
        """
        Records the newest release the report gives the pin `holder` and
        returns the releases `holding` names for it.
        """
        asked.append((holder.name, reports.newest(holder)))
        return [lift.Held(None, *each) for each in holding[holder.name]]

    monkeypatch.setattr(lift, "pins", lambda: found)
    monkeypatch.setattr(lift, "alerts", lambda: [])
    monkeypatch.setattr(lift.Pin, "held", held)
    monkeypatch.setattr(
        lift.Reports,
        "read",
        lambda scripts: lift.Reports({("mise", "rust", "1.98.1"): "1.99.0"})
    )

    lifts, waiting = lift.table()

    assert sorted(asked) == [
        ("clap", "4.6.7"),
        ("rust", "1.99.0"),
        ("zizmor", "1.31.0")
    ]
    assert [(each.name, each.version) for each in waiting] == [
        ("clap", "4.6.8"),
        ("rust", "1.99.2"),
        ("rust", "1.99.10"),
        ("zizmor", "1.32.0")
    ]
    assert [(each.name, each.newest) for each in lifts] == [("rust", "1.99.0")]


def test_table_holds_back_one_release_of_several_crates_once(
    lift        : ModuleType,
    monkeypatch : MonkeyPatch,
    workdir     : Callable[[dict[str, str]], Path]
):
    """
    Pins that the `ruff_*` crates, published seconds apart, list a release
    Cargo's cooldown holds back once under the row's name, at the earliest
    time any of them clears, beside the release `[package.metadata.ruff]`
    names, which no cooldown covers.
    """
    workdir({".cargo/config.toml": '[registry]\nglobal-min-publish-age = "24 hours"\n'})
    published = {
        "ruff_python_ast"    : WHEN + timedelta(seconds=2),
        "ruff_python_parser" : WHEN,
        "ruff_text_size"     : WHEN + timedelta(seconds=9)
    }
    crates = [lift.Pin(
        None,
        "ruff",
        package,
        "cargo",
        "0.0.22"
    ) for package in published]
    release = lift.Pin(None, "ruff", "ruff", "", "0.15.0")
    monkeypatch.setattr(lift, "pins", lambda: [*crates, release])
    monkeypatch.setattr(
        lift.Pin,
        "released",
        lambda holder, version: lift.Release(version, published[holder.package])
    )
    monkeypatch.setattr(
        lift.Reports,
        "read",
        lambda scripts: lift.Reports({}, {crate.reported: "0.0.23" for crate in crates})
    )

    assert lift.table() == (
        [],
        [lift.Held(WHEN + timedelta(hours=24), "ruff", "0.0.23")]
    )


def test_table_lists_the_held_releases_where_no_pin_trails(
    lift        : ModuleType,
    monkeypatch : MonkeyPatch
):
    """
    Pins that the releases the cutoff holds back still list where every pin
    stands at the newest release its report gives.
    """
    zizmor = pin(
        keys    = ("tools", "zizmor"),
        lift    = lift,
        name    = "zizmor",
        path    = ".mise/config.toml",
        source  = "mise",
        written = "1.31.0"
    )
    waiting = [lift.Held(None, "zizmor", "1.31.1")]
    monkeypatch.setattr(lift, "pins", lambda: [zizmor])
    monkeypatch.setattr(lift.Pin, "held", lambda holder, reports: waiting)
    monkeypatch.setattr(lift.Reports, "read", lambda scripts: lift.Reports({}))

    assert lift.table() == ([], waiting)


def test_tagged_reads_an_annotated_tag_as_the_commit_beneath_it(
    fp   : FakeProcess,
    lift : ModuleType
):
    """
    Pins that a lightweight tag maps to the commit it names and that an
    annotated tag maps to the commit `ls-remote` peels it to, whichever line
    comes first, since that commit is the one a workflow pins.
    """
    fp.register(
        ["git", "ls-remote", "--tags", "https://github.com/owner/action"],
        stdout = f"{NEW}\trefs/tags/v2^{{}}\n{OLD}\trefs/tags/v1\n{OLD}\trefs/tags/v2\n"
    )

    assert lift.tagged("owner/action") == {"v1": OLD, "v2": NEW}


@mark.parametrize("breaking", [{"jdx/mise-action", "ruff"}])
def test_tried_prints_each_result_beside_a_log_of_its_own(
    capsys   : CaptureFixture[str],
    lift     : ModuleType,
    logs     : list[Path],
    tmp_path : Path
):
    """
    Pins that each attempt logs to a file of its own under the trial's
    directory, replacing the `/` in a repository's name with `-`, and prints
    its result beside that file's path, and that a last line says every
    major lift stays held back.
    """
    lift.tried(set(), lifting(lift, ["jdx/mise-action", "ruff"]))

    assert [log.name for log in logs] == [
        "with-every-lift.log", "holding-back-every-major-lift.log",
        "holding-back-jdx-mise-action.log", "holding-back-ruff.log"
    ]
    assert {log.parent for log in logs} == {*tmp_path.iterdir()}
    assert capsys.readouterr().out.splitlines() == [
        f"failed with every lift, logged at {logs[0]}",
        f"passed holding back every major lift, logged at {logs[1]}",
        f"failed holding back jdx/mise-action, logged at {logs[2]}",
        f"failed holding back ruff, logged at {logs[3]}",
        "no single hold passed, so every major lift stays held back"
    ]


@mark.parametrize("breaking", [{"serde"}])
@mark.parametrize(
    ("names", "holds", "attempts"),
    [
        param(
            ["ruff", "serde", "typescript"],
            set(),
            [EVERY, MAJORS],
            id = "two majors"
        ),
        param(
            ["ruff", "serde"],
            set(),
            [EVERY, "holding-back-ruff"],
            id = "lone major"
        ),
        param(["serde"], set(), [EVERY], id = "no major"),
        param(["ruff", "serde"], {"ruff"}, [EVERY], id = "every major given")
    ]
)
def test_tried_stops_where_the_failure_remains_with_every_major_lift_held_back(
    attempts : list[str],
    holds    : set[str],
    lift     : ModuleType,
    logs     : list[Path],
    names    : list[str]
):
    """
    Pins that a failure that remains with every major lift held back stops
    the task after the one attempt holding them back, exiting with exactly
    `STOPPED`, and that no attempt repeats where the first already held
    every major lift back.
    """
    with raises(SystemExit) as stopped:
        lift.tried(holds, lifting(lift, names))

    assert stopped.value.code == STOPPED
    assert [log.stem for log in logs] == attempts


@mark.parametrize(
    ("name", "source", "anchored", "upgraded"),
    [
        param("maturin", "mise", False, True, id = "mise tool"),
        param("ruff", "mise", False, False, id = "ruff tool moving with its crates"),
        param("actions/cache", "action", False, True, id = "unanchored action"),
        param("actions/cache", "action", True, False, id = "anchored action"),
        param("vite", "bun", False, False, id = "site package"),
        param("toml", "cargo", False, False, id = "crate")
    ]
)
def test_upgraded_names_the_pins_a_command_writes(
    anchored : bool,
    lift     : ModuleType,
    name     : str,
    source   : str,
    upgraded : bool
):
    """
    Pins that a mise tool and an unanchored Action are the pins whose home a
    command writes, while the `ruff` tool, an anchored Action, and a pin of
    any other source stay for the lift to write.
    """
    assert lift.Pin(None, name, name, source, "1.0.0", anchored).upgraded is upgraded


def test_upgraded_leaves_the_ruff_tool_to_its_crates(
    fp   : FakeProcess,
    lift : ModuleType
):
    """
    Pins that a row holding the `ruff` tool runs no upgrade command, since
    the tool moves with the crates of its row, and comes back unchanged.
    """
    lifted = [
        row(
            current = "0.15.22",
            lift    = lift,
            name    = "ruff",
            newest  = "0.17.0",
            pins    = (
                pin(
                    keys    = ("tools", "ruff"),
                    lift    = lift,
                    name    = "ruff",
                    path    = ".mise/config.toml",
                    source  = "mise",
                    written = "0.15.22"
                ),
            )
        )
    ]

    assert lift.upgraded(lifted) == lifted
    assert not fp.calls


def test_upgraded_takes_the_version_bun_resolved_and_runs_pinact(
    fp   : FakeProcess,
    lift : ModuleType,
    tree : Path
):
    """
    Pins that the upgrade commands run once for a tool, an Action, and the
    site packages off a prerelease, that each row takes the version its
    command wrote for every other home, and that the manifest keeps its
    own text.
    """
    config   = tree / ".mise/config.toml"
    manifest = tree / "site/package.json"
    workflow = tree / ".github/workflows/ci.yml"
    before   = manifest.read_text()
    (tree / ".github/workflows/deploy.yml").write_text(
        f"steps:\n  - uses : &r actions/cache/save@{OLD}\n"
    )

    def resolve(_: object):
        """
        Writes the manifest `bun update` leaves, a caret ahead of the
        version.
        """
        manifest.write_text('{"devDependencies": {"vite": "^8.3.2"}}')

    fp.register(
        UPGRADE,
        callback = lambda _: config.write_text(
            config.read_text().replace('"1.15.0"', '"1.16.0"')
        )
    )
    fp.register(BUN, callback=resolve)
    pinact = [
        "mise", "x", "--", "pinact", "run",
        "--update", "--min-age", "3", "--include", "^actions/cache(/|$)"
    ]
    fp.register(
        pinact,
        callback = lambda _: workflow.write_text(
            workflow.read_text().replace(f"save@{OLD}", f"save@{NEW}")
        )
    )
    maturin = pin(
        lift    = lift,
        name    = "maturin",
        path    = ".mise/config.toml",
        source  = "mise",
        written = "1.15.0"
    )
    wheel = pin(
        lift    = lift,
        name    = "maturin",
        path    = ".github/actions/wheel/action.yml",
        source  = "",
        written = "1.15.0"
    )
    beta = pin(
        lift    = lift,
        name    = "typescript",
        path    = "site/package.json",
        source  = "bun",
        written = "7.1.0-beta"
    )
    vite = pin(
        lift    = lift,
        name    = "vite",
        path    = "site/package.json",
        source  = "bun",
        written = "8.3.0"
    )
    action = pin(
        lift    = lift,
        name    = "actions/cache",
        path    = ".github/workflows/ci.yml",
        source  = "action",
        written = OLD
    )
    anchored = lift.Pin(action.home, action.name, action.package, "action", OLD, True)
    badge    = pin(
        lift    = lift,
        name    = "maturin",
        parts   = 2,
        path    = ".github/README.md",
        pattern = "x",
        source  = "",
        written = "1.15"
    )
    ruff = row(
        current = "0.15.22",
        lift    = lift,
        name    = "ruff",
        newest  = "0.17.0",
        pins    = (
            pin(
                keys    = ("tools", "ruff"),
                lift    = lift,
                name    = "ruff",
                path    = ".mise/config.toml",
                source  = "mise",
                written = "0.15.22"
            ),
        )
    )

    moved = lift.upgraded(
        [
            row(
                current = "8.3.0",
                lift    = lift,
                name    = "vite",
                newest  = "8.3.4",
                pins    = (vite,)
            ),
            row(
                current = OLD,
                lift    = lift,
                name    = "actions/cache",
                newest  = "v5",
                pins    = (action,)
            ),
            row(
                current = "1.15.0",
                lift    = lift,
                name    = "maturin",
                newest  = "1.17.0",
                pins    = (maturin, wheel, badge)
            ),
            row(
                current = "7.1.0-beta",
                lift    = lift,
                name    = "typescript",
                newest  = "7.2.0-dev",
                pins    = (beta,)
            ),
            ruff
        ]
    )

    assert [list(call) for call in fp.calls] == [UPGRADE, pinact, BUN]
    assert moved[1].edits == set()
    assert row(
        current = OLD,
        lift    = lift,
        name    = "actions/cache",
        newest  = "v5",
        pins    = (anchored,)
    ).edits == {(action.home, "v5", OLD)}
    assert manifest.read_text() == before
    assert moved[0].targets == {"8.3.0": "8.3.2"}
    assert moved[1].targets == {OLD: NEW}
    assert moved[2].targets == {"1.15.0": "1.16.0", "1.15": "1.16"}
    assert moved[4] == ruff
    assert moved[3].targets == {"7.1.0-beta": "7.2.0-dev"}


def test_waiting_lists_each_held_release_under_each_window(lift: ModuleType):
    """
    Pins the sentence naming each window above the held table, and each row
    beside the time its release clears, empty where no time is known.
    """
    held = [
        lift.Held(WHEN + timedelta(hours=24), "rust", "1.99.1"),
        lift.Held(None, "zizmor", "1.32.0")
    ]

    assert lift.waiting(held).splitlines() == [
        "mise's `minimum_release_age`, Cargo's `global-min-publish-age`, bun's "
        "`minimumReleaseAge`, uv's `exclude-newer`, and `pinact`'s `--min-age` "
        "hold these releases back from every write until each clears:",
        "",
        "| **Pin**  | **Release** | **Clears**           |",
        "|----------|-------------|----------------------|",
        "| `rust`   | `1.99.1`    | 2026-10-02 00:00 UTC |",
        "| `zizmor` | `1.32.0`    |                      |"
    ]


def test_write_moves_every_home_and_each_lifted_package(
    capsys : CaptureFixture[str],
    fp     : FakeProcess,
    lift   : ModuleType,
    tree   : Path
):
    """
    Pins that a write moves every home of each lift, keeping the aligned
    layout of each manifest, locks and installs the tools a lifted mise pin
    names, names each lifted crate and each lifted project requirement to
    its manager under the written toolset, and runs `mise relock`, leaving
    the virtualenv in place where the `python` pin stays.
    """
    cargo = ["mise", "x", "--", "cargo", "update", "--package", "serde@1.0.229"]
    uv    = [
        "mise", "x", "--", "uv", "lock",
        "--project", "crate", "--upgrade-package", "pytest"
    ]
    lifted = [
        row(
            current = "1.15.0",
            lift    = lift,
            name    = "maturin",
            newest  = "1.16.0",
            pins    = (
                pin(
                    keys    = ("tools", "maturin"),
                    lift    = lift,
                    name    = "maturin",
                    path    = ".mise/config.toml",
                    source  = "mise",
                    written = "1.15.0"
                ),
            )
        ),
        row(
            current = "1.0.229",
            lift    = lift,
            name    = "serde",
            newest  = "1.0.230",
            pins    = (pin(
                keys    = ("workspace", "dependencies", "serde"),
                lift    = lift,
                name    = "serde",
                path    = "Cargo.toml",
                source  = "cargo",
                written = "1.0.229"
            ),)
        ),
        row(
            current = "9.1.1",
            lift    = lift,
            name    = "pytest",
            newest  = "9.2.0",
            pins    = (pin(
                lift    = lift,
                name    = "pytest",
                source  = "uv",
                written = "9.1.1"
            ),)
        ),
        row(
            current = "8.3.0",
            lift    = lift,
            name    = "vite",
            newest  = "8.3.4",
            pins    = tuple(
                pin(
                    lift    = lift,
                    name    = "vite",
                    path    = "site/package.json",
                    pattern = each,
                    source  = "bun",
                    written = "8.3.0"
                )
                for each in [r'"vite"\s*:\s*"[^"]*"', r'"vite@8.3.0"']
            )
        )
    ]
    for command in [UPGRADE, *TOOLS, cargo, uv]:
        fp.register(command)
    fp.register(
        BUN,
        callback = lambda _: (tree / "site/package.json").write_text(
            '{"devDependencies": {"vite": "^8.3.4"}}'
        )
    )
    fp.register(SYNC, stdout=" M Cargo.lock\n")
    (tree / "crate/.venv").mkdir(parents=True)

    lift.write(lifted)

    assert (tree / ".mise/config.toml").read_text() == TREE[".mise/config.toml"]
    assert (tree / "Cargo.toml").read_text() == (
        TREE["Cargo.toml"].replace('"1.0.229"', '"1.0.230"')
    )
    assert (tree / "site/package.json").read_text() == (
        TREE["site/package.json"].replace("8.3.0", "8.3.4")
    )
    assert [list(call) for call in fp.calls] == [UPGRADE, BUN, *TOOLS, cargo, uv, SYNC]
    assert capsys.readouterr().out == " M Cargo.lock\n"
    assert (tree / "crate/.venv").is_dir()


def test_write_removes_the_virtualenv_where_python_moves(
    fp   : FakeProcess,
    lift : ModuleType,
    tree : Path
):
    """
    Pins that a write lifting the `python` pin removes the virtualenv the
    mise config declares once the new Python is installed, so mise creates
    it again on that Python rather than keeping the one it replaced.
    """
    for command in [["mise", "upgrade", "--bump", "python"], *TOOLS, SYNC]:
        fp.register(command)
    (tree / "crate/.venv/bin").mkdir(parents=True)

    lift.write(
        [row(
            current = "3.14.6",
            lift    = lift,
            name    = "python",
            newest  = "3.15.0",
            pins    = (pin(
                lift    = lift,
                name    = "python",
                source  = "mise",
                written = "3.14.6"
            ),)
        )]
    )

    assert not (tree / "crate/.venv").exists()
    assert [list(call) for call in fp.calls] == [
        ["mise", "upgrade", "--bump", "python"],
        *TOOLS,
        SYNC
    ]


def test_write_runs_only_the_relock_for_an_npm_lift(
    fp   : FakeProcess,
    lift : ModuleType,
    tree : Path
):
    """
    Pins that a lift touching no mise pin, crate, or locked Python package
    runs `bun update --latest` and `mise relock` alone.
    """
    fp.register(BUN)
    fp.register(SYNC)
    vite = pin(
        lift    = lift,
        name    = "vite",
        path    = "site/package.json",
        pattern = r'"vite"\s*:\s*"[^"]*"',
        source  = "bun",
        written = "8.3.0"
    )

    lift.write(
        [row(
            current = "8.3.0",
            lift    = lift,
            name    = "vite",
            newest  = "8.3.4",
            pins    = (vite,)
        )]
    )

    assert [list(call) for call in fp.calls] == [BUN, SYNC]


@mark.parametrize(
    ("upgraded_tool", "days"),
    [
        param("hk", 4, id = "apple silicon upgrades hk"),
        param("cargo:hk", 4, id = "intel mac upgrades cargo:hk"),
        param("hk", 1, id = "cargo still holds the version mise wrote")
    ]
)
def test_write_synchronizes_platform_split_mise_tools(
    days          : int,
    fp            : FakeProcess,
    lift          : ModuleType,
    upgraded_tool : str,
    workdir       : Callable[[dict[str, str]], Path]
):
    """
    Pins that when `mise upgrade --bump` moves only the active declaration
    of a platform-split tool, the write rewrites the inactive declaration to
    that same version only if both backends have cleared it. Otherwise, both
    the config and lockfile retain their original contents.
    """
    root = workdir(
        {
            ".mise/config.toml": (
                "[tools]\n"
                '"cargo:hk" = { version = "2.19.0", os = ["macos/x64"] }\n'
                'hk         = { version = "2.19.0", '
                'os = ["linux", "macos/arm64", "windows"] }\n'
            )
        }
    )
    config = root / ".mise/config.toml"
    lock   = root / ".mise/mise.lock"
    lock.write_bytes(b'[[tools.hk]]\r\nversion = "2.19.0"\r\n')

    def upgrade(_: object):
        """
        Rewrites only the active declaration of `hk` to `"2.19.5"`, leaving
        the other platform's declaration at `"2.19.0"`.
        """
        home = lift.Home(".mise/config.toml", keys=("tools", upgraded_tool))
        lock.write_bytes(b'[[tools.hk]]\nversion = "2.19.5"\n')
        config.write_text(
            home.rewrite("2.19.5", "2.19.0", config.read_text()),
            encoding = "utf-8"
        )

    fp.register(["mise", "upgrade", "--bump", "cargo:hk", "hk"], callback=upgrade)
    fp.register(CUTOFF, stdout="3d")
    now  = datetime.now(UTC)
    when = lambda age: (now - timedelta(days=age)).isoformat()
    for tool in lift.mise_pins():
        age = 5 if tool.package == upgraded_tool else days
        fp.register(
            [*REMOTE[:-1], tool.package],
            stdout = dumps(
                [
                    {"version": "2.20.0", "created_at": when(4)},
                    {"version": "2.19.5", "created_at": when(age)}
                ]
            )
        )
    for command in [*TOOLS, SYNC]:
        fp.register(command)

    lifted = lift.Lift.of(
        "hk",
        lift.mise_pins(),
        lift.Reports({("mise", upgraded_tool, "2.19.0"): "2.20.0"})
    )
    if days < 3:
        before = config.read_bytes(), lock.read_bytes()
        with raises(SystemExit, match="hk 2.19.5"):
            lift.write([lifted])
        assert (config.read_bytes(), lock.read_bytes()) == before
        return
    lift.write([lifted])

    after = lift.mise_pins()
    assert lift.agreed("hk", after) == "2.19.5"
    assert {each.package: each.written for each in after} == {
        "cargo:hk" : "2.19.5",
        "hk"       : "2.19.5"
    }
