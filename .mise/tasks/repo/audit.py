#!/usr/bin/env -S uv run --script
# MISE alias="invariants"
# MISE depends=["repo:test", "repo:vitest"]
# MISE description="Audit the CI invariants no other gate covers"
# /// script
# requires-python = ">=3.11"
# dependencies = ["pyyaml==6.0.3"]
# ///
"""
Audits the CI invariants no other gate covers, exiting nonzero if any of
them fails.

    parity     Every cross-config pin and shared declaration agrees across
               its homes.
    exact      Every entry of a dependency table, `overrides`, or
               `resolutions` in `site/package.json` pins one exact version,
               so each range `bun add` writes fails the audit, named by its
               package.
    labels     Every label `release.yml`, an issue template, or the label
               table in `CONTRIBUTING.md` names is declared in
               `.github/labels.toml` and described the same way there. Every
               registry label sits in exactly one release-notes category,
               every color is six lowercase hex digits no other label uses,
               and each rule family's label takes the color and the
               description the docs site gives that family.
    forms      No issue template carries a release number, so a version bump
               edits no file under `.github/ISSUE_TEMPLATE/`.
    manifests  No composite action manifest carries a YAML anchor, which
               the runner rejects before any step runs.
    privileges No job holding a write permission or an OIDC token has a step
               restoring a cache, directly or through a composite in this
               repository, unless the `jdx/mise-action` step passes `cache` as
               `false` or forwards a `false` its composite's caller passed.
    triggers   Both `deploy.yml` triggers select every file the site build
               declares as a source, the `module.yml` push trigger selects
               every file the wasm module is built from, the `draft.yml`
               push trigger filters on the `main` branch alone, and the
               `lock:sync` sources cover every project config file
               declaring a tool.
    patterns   Every `sources` pattern a task declares, short of one naming a
               task's `outputs`, and every `paths` entry a workflow trigger
               filters on selects a tracked file.
    inputs     Every task whose sources leave out git-ignored files adds back
               each ignored task output its earlier entries select, short of
               one written by a task with sources that it depends on.
    stamps     Every cache restore bringing back a task's `outputs` is
               followed by a step touching the restored files on a hit, so
               mise reads them as current.
    caches     Every cache save in `deploy.yml` and the composites it calls
               skips `pull_request` events, every `restore-keys` entry there
               is a prefix of its `key`, and every cached `path` is a folder
               the site code, a `provision` task, or a task's `outputs`
               reads.
    gates      The checks the `main` ruleset requires are the names of the
               jobs the pull-request workflows end on, one workflow to a
               name, each job waiting on every other in its workflow,
               running however they end, and taking that name off a draft
               alone, and none of those workflows filters its trigger on
               paths.
    drafts     Every `pull_request` trigger runs on the `READY_TYPES`, and
               every job of its workflow ends its `if` on the `DRAFT_GUARD`,
               so a draft runs no job until it is marked ready, and no
               `cancel-in-progress` there cancels a run for a draft.
    checks     Every row of the checks table in `CONTRIBUTING.md` names a
               check its workflows run, every task a row names is one
               `mise tasks` lists, every task outside the `gha` group a
               check runs matches its row by name, alias, or `depends`
               entry, and every matrix check has a row.
    tasks      Every task passes `mise tasks validate`, so no alias is shared
               and no dependency names a task that does not exist, and no
               alias matches a command or a command's own alias in
               `mise --help`, since mise runs that command ahead of the task.
    scripts    Every tool in `.mise/bin` resolves on the path from `site/` to
               its script, none of those scripts is a symlink, each docs-site
               script passes its arguments to `site/node_modules/.bin/<tool>`
               as given within ten seconds and matches the first byte for
               byte, and no task or library under `.mise/` runs `bunx`,
               `bun x`, or `npx`.
    suffixes   Every tracked file whose shebang runs `uv run --script` or
               which carries a PEP 723 `script` block ends in `.py`, so
               `py:lint` reads it.
    filters    Every file the audit reads sits inside the paths of a set of
               checks in `checks.toml` that runs the audit.

Findings surface as `::error::` annotations naming the divergence or file,
whereas a warning `mise tasks validate` reports surfaces as a `::warning::`
annotation.
"""

from collections     import Counter, defaultdict
from collections.abc import Iterator
from dataclasses     import dataclass
from functools       import cache
from itertools       import chain, product
from json            import loads as json_loads
from os              import environ, killpg
from pathlib         import Path
from re              import MULTILINE, escape, findall, fullmatch, search, sub
from runpy           import run_path
from signal          import SIGKILL
from subprocess      import DEVNULL, PIPE, Popen, TimeoutExpired, check_output, run
from tempfile        import TemporaryDirectory
from tomllib         import loads
from typing          import NoReturn
from yaml            import AnchorToken, BaseLoader, load_all, scan

ALWAYS = "${{ always() && !github.event.pull_request.draft }}"
BRIEF  = (
    r"\$\{\{ github\.event_name == 'pull_request' && "
    r"!github\.event\.pull_request\.draft && '([^']+)' \|\| '([^']+)' \}\}"
)
CACHE_GUARD       = r"\$\{\{ github\.event_name != 'pull_request'(?: && [^|]+)? \}\}"
CACHING: set[str] = {
    "actions/cache", "actions/cache/restore",
    "jdx/mise-action", "jdx/mr-boxington-action"
}
CHECKS      = ".github/scripts/checks.toml"
DRAFT_GUARD = r"\$\{\{ (?:[^|]+ && )?!github\.event\.pull_request\.draft \}\}"
ESCAPES: dict[int, str] = str.maketrans({"%": "%25", "\n": "%0A", "\r": "%0D"})
EXACT = (
    r"(?:0|[1-9]\d*)\.(?:0|[1-9]\d*)\.(?:0|[1-9]\d*)"
    r"(?:-[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)?(?:\+[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)?"
)
PROPERTY_ESCAPES : dict[int, str] = ESCAPES | str.maketrans({",": "%2C", ":": "%3A"})
READ             : set[str]       = set()
READY_TYPES      : set[str]       = {
    "opened", "ready_for_review", "reopened", "synchronize"
}
RUN          = r"\bmise run (?:-c --report-file \S+ )?"
SCRIPT_BLOCK = r"(?m)^# /// script$\s(?:^#(?:| .*)$\s)+^# ///$"
STEP_LINE  = r"(?m)^[ \t]+(?:- )?(?:name|uses)[ \t]*:[ \t]*(?:&[\w-]+[ \t]+)?{}[ \t]*$"
USES       = r"uses\s*:\s*(?:&[\w-]+\s+)?([\w.-]+/[\w./-]+)@(\S+)"
UV_SHEBANG = r"^#!.*\buv run --script\b"
filtered   = run_path(str(Path(__file__).parents[1] / "gha/plan.py"))["filtered"]


@dataclass(frozen=True)
class Report:
    """
    Holds one check a workflow's jobs report, the names a row may cover it
    by, whether a matrix fans it out, its name, the tasks its steps run, and
    the script its steps run.
    """

    covers : set[str]
    matrix : bool
    name   : str
    runs   : list[str]
    script : str


def action_pin(action: str, key: str) -> str:
    """
    Reads the `key` input pinned in the `action` composite action.
    """
    return matched(
        message = f"no {key} pin in {action}/action.yml",
        path    = manifest(action),
        pattern = rf"{key}\s*:\s*v?(\S+)"
    )


def action_pins() -> list[tuple[str, str, str]]:
    """
    Builds one parity pair per repeat of a third-party action pin, with or
    without a YAML anchor before it, comparing every later home's commit
    against the first home's.
    """
    homes = defaultdict(list)
    for path in sorted(Path(".github").rglob("*.y*ml")):
        for action, pin in findall(USES, read(path)):
            homes[action].append((str(path), pin))

    return [
        (f"{action} in {first} ↔ {home}", pin, repeat)
        for action, [(first, pin), *rest] in sorted(homes.items())
        for home, repeat in rest
    ]


def annotate(message: str, level: str = "error", **location):
    """
    Prints the workflow command raising a `level` annotation for `message`,
    located to a file and line when `location` is given. The message and
    each location value are escaped the way `@actions/core` escapes a
    command's message and its properties, which the runner reverses when it
    reads the annotation.
    """
    props = ",".join(
        f"{key}={str(value).translate(PROPERTY_ESCAPES)}"
        for key, value in location.items()
    )
    escaped = message.translate(ESCAPES)
    print(f"::{level} {props}::{escaped}" if props else f"::{level}::{escaped}")


def badge(svg: str) -> str:
    """
    Reads the `<major>.<minor>` token from the README badge line whose link
    target carries `svg`.
    """
    return matched(
        message = f"no README.md badge line carries {svg!r}",
        path    = ".github/README.md",
        pattern = rf"{svg}.*?(\d+\.\d+)\+"
    )


def build_requirement(name: str) -> str:
    """
    Reads the exact version `crate/pyproject.toml` pins for the `name` build
    requirement.
    """
    for requirement in toml("crate/pyproject.toml")["build-system"]["requires"]:
        if requirement.startswith(name):
            return extract(
                message = f"{name} build requirement is not an exact pin",
                pattern = r"==\s*(\S+)",
                text    = requirement
            )
    fail(f"no build-system requirement named {name!r}")


def cache_faults(folders: set[str], step: dict) -> list[str]:
    """
    Describes each property the `actions/cache` family `step` breaks: a save
    whose `if` does not fully match the `CACHE_GUARD`, the guard alone or
    followed by a `||`-free `&&` condition, a `restore-keys` entry no prefix
    of its `key`, and a `path` entry outside `folders`.
    """
    action   = step.get("uses", "").partition("@")[0]
    settings = step.get("with", {})
    key      = settings.get("key", "")
    saves    = action in {"actions/cache", "actions/cache/save"}
    return [
        *(
            [
                "saves under an if other than the pull_request guard, alone or "
                "joined by &&"
            ]
            if saves and not fullmatch(CACHE_GUARD, step.get("if", ""))
            else []
        ),
        *(
            f"restores {prefix!r}, no prefix of its key {key!r}"
            for prefix in map(str.strip, settings.get("restore-keys", "").splitlines())
            if not key.startswith(prefix)
        ),
        *(
            f"caches {folder!r}, a folder no site module or task reads"
            for folder in map(str.strip, settings.get("path", "").splitlines())
            if folder and folder not in folders
        )
    ]


def cache_steps(path: Path, steps: list[dict]) -> Iterator[tuple[Path, dict]]:
    """
    Yields every `actions/cache` family step among `steps`, read from the
    file at `path`, beside that file, descending into the steps of each
    composite a step calls from this repository by a `./` or `$/` path.
    """
    for step in steps:
        if (uses := step.get("uses", "")).startswith(("./", "$/")):
            composite = Path(uses[2:], "action.yml")
            yield from cache_steps(composite, yaml(composite)["runs"].get("steps", []))
        elif uses.partition("@")[0] in {
            "actions/cache", "actions/cache/restore", "actions/cache/save"
        }:
            yield path, step


def caches() -> int:
    """
    Reports every `actions/cache` family step of `deploy.yml`, or of a
    composite it calls, breaking a property `cache_faults` reads, locating
    each to the line naming the step in its own file, or to the line of its
    `uses` where it carries no name, once however often the composite is
    called. A save running on a pull request spends the cache quota on an
    entry only that pull request's reruns restore. A `restore-keys` entry
    that is no prefix of its `key` matches no entry saved under that key,
    and a `path` nothing reads restores a folder the build ignores, each
    leaving the store cold. A `restore-keys` entry restores the newest entry
    whose key starts with it, per GitHub's dependency caching reference.
    """
    deploy  = Path(".github/workflows/deploy.yml")
    folders = reader_folders()
    return located(
        findings = list(
            dict.fromkeys(
                (
                    f"the {label!r} step {fault}",
                    path,
                    lined(path, STEP_LINE.format(escape(label)))
                )
                for job in yaml(deploy)["jobs"].values()
                for path, step in cache_steps(deploy, job.get("steps", []))
                for label in [step.get("name", step["uses"])]
                for fault in cache_faults(folders, step)
            )
        )
    )


def cancel_in_progress(flow: dict) -> str:
    """
    Reads the `cancel-in-progress` of the `concurrency` mapping of `flow`,
    `false` where the workflow sets none.
    """
    concurrency = flow.get("concurrency")
    return (
        concurrency.get("cancel-in-progress", "false")
        if isinstance(concurrency, dict)
        else "false"
    )


def cargo_lock_version(name: str) -> str:
    """
    Reads the version `Cargo.lock` resolves for the `name` package.
    """
    for package in toml("Cargo.lock")["package"]:
        if package["name"] == name:
            return package["version"]
    fail(f"no Cargo.lock package named {name!r}")


def cargo_manifests(paths: list[str]) -> list[str]:
    """
    Selects every member manifest among `paths`, sorted.
    """
    return sorted(path for path in paths if path.endswith("/Cargo.toml"))


def checks() -> int:
    """
    Reports every drift between the checks table in `CONTRIBUTING.md` and
    the pull-request workflows. A task a check runs matches its row where
    the row names that task, one of its aliases, or a task it depends on.
    """
    listed  = tasks_listed()
    aliases = {
        alias: name
        for name, task in listed.items()
        for alias in [name, *task["aliases"]]
    }
    reaches = {name: {name, *dependencies(name)} for name in listed}
    carried = {flow["name"]: reported(path) for path, flow in pull_request_runs()}

    blank, unknown, absent, unlisted, strays, named = [set() for _ in range(6)]
    for row, flows, local, _ in table("Row"):
        checked, workflows = quoted(row), quoted(flows)
        claimed            = {aliases.get(task, task) for task in invoked(local)}
        if not (checked and workflows):
            blank.add(row)
        unknown  |= set(workflows) - carried.keys()
        unlisted |= claimed - listed.keys()
        for flow, check in product(workflows, checked):
            reports = [
                report
                for report in carried.get(flow, [])
                if check in report.covers
            ]
            if flow in carried and not reports:
                absent.add(f"{check} in {flow}")
            for report in reports:
                named.add((flow, report.name))
                strays |= {
                    f"{report.name} in {flow} runs {task}"
                    for task in (aliases.get(each, each) for each in report.runs)
                    if not task.startswith("gha:")
                    if claimed.isdisjoint(reaches.get(task, {task}))
                }

    return flagged(
        findings = [
            (blank,    "CONTRIBUTING.md check rows naming no check or no workflow"),
            (
                unknown,
                "CONTRIBUTING.md check rows naming a workflow no pull request runs"
            ),
            (
                absent,
                "CONTRIBUTING.md check rows naming a check its workflow does not run"
            ),
            (
                unlisted,
                "CONTRIBUTING.md check rows naming a task mise tasks does not list"
            ),
            (strays,   "checks running a task their CONTRIBUTING.md row does not name"),
            (
                {
                    f"{report.name} in {flow}"
                    for flow, reports in carried.items()
                    for report in reports
                    if report.matrix and (flow, report.name) not in named
                },
                "matrix checks no CONTRIBUTING.md row names"
            )
        ]
    )


def dependencies(task: str) -> list[str]:
    """
    Lists the name of every task `task` depends on, reducing an entry that
    passes arguments to the name of the task it runs.
    """
    return [
        each if isinstance(each, str) else each[0]
        for each in tasks_listed()[task]["depends"]
    ]


def drafts() -> int:
    """
    Reports every `pull_request` trigger omitting one of the `READY_TYPES`,
    and every job of a pull-request workflow whose `if` does not fully
    match the `DRAFT_GUARD`, the guard alone or a `||`-free condition ending
    on `&&` and the guard, and every `cancel-in-progress` that is neither
    `false` nor ending on the guard, since a skipped draft run would cancel
    a ready one, locating each to the line its key opens on.
    """
    flows = pull_request_runs()
    return located(
        findings = [
            *(
                (
                    f"the pull_request trigger omits the types {sorted(missing)}",
                    path,
                    opening("pull_request", path)
                )
                for path, flow in pull_request_workflows()
                if (
                    missing := READY_TYPES - set(
                        events(flow)["pull_request"].get("types", [])
                    )
                )
            ),
            *(
                (
                    f"the {name} job runs on a draft, its if lacking the draft guard",
                    path,
                    opening(name, path)
                )
                for path, flow in flows
                for name, job in flow["jobs"].items()
                if not fullmatch(DRAFT_GUARD, job.get("if", ""))
            ),
            *(
                (
                    "the concurrency lets a draft run cancel a run in progress", path,
                    lined(
                        path,
                        r"(?m)^  cancel-in-progress\s*:",
                        r"(?m)^concurrency\s*:"
                    )
                )
                for path, flow in flows
                if (cancel := cancel_in_progress(flow)) != "false"
                if not fullmatch(DRAFT_GUARD, cancel)
            )
        ]
    )


def events(flow: dict) -> dict[str, dict]:
    """
    Maps each trigger key of `flow` to the mapping under it, empty where
    `on` is a scalar or a list or the key carries no mapping.
    """
    triggers = flow["on"]
    if not isinstance(triggers, dict):
        triggers = dict.fromkeys([triggers] if isinstance(triggers, str) else triggers)
    return {
        event: settings if isinstance(settings, dict) else {}
        for event, settings in triggers.items()
    }


def exact() -> int:
    """
    Reports every entry of a dependency table, `overrides`, or `resolutions`
    in `site/package.json` whose version is a range rather than one version
    in the grammar https://semver.org/ sets, which `EXACT` spells, naming
    each by its package.
    """
    package = json_loads(read("site/package.json"))
    return flagged(
        findings = [
            (
                {
                    f"{name}@{version}"
                    for table in (
                        "dependencies", "devDependencies", "optionalDependencies",
                        "overrides", "peerDependencies", "resolutions"
                    )
                    for name, version in package.get(table, {}).items()
                    if not fullmatch(EXACT, version)
                },
                "site/package.json dependencies written as a range rather than an "
                "exact version"
            )
        ]
    )


def extract(message: str, pattern: str, text: str) -> str:
    """
    Finds the first capture of `pattern` in `text`.
    """
    if match := search(pattern, text):
        return match[1]
    fail(message)


def fail(message: str) -> NoReturn:
    """
    Emits an error annotation for `message` and exits nonzero.
    """
    annotate(message)
    raise SystemExit(1)


def families() -> dict[str, tuple[str, str | None]]:
    """
    Reads the color and the description the docs site gives each rule
    family, keyed by the GitHub label that family carries, its badge
    from `FAMILY_META` followed by its name. The color is the palette
    hue `FAMILIES` maps the family to, and the description is the one its
    rule-index page declares, without its leading `Covers the ` or its
    closing period. The `docs` family's label covers documentation at large
    rather than the docstring rules alone, so it takes no description from
    its page. A family without a badge, a hue, or a rule-index page fails
    the audit.
    """
    registries = "site/.vitepress/lib/shared/families.json"
    meta       = json_loads(read(registries))
    palette    = read("site/.vitepress/lib/shared/palette.ts")
    hues       = dict(
        findall(r"^\s*'?([\w-]+)'?\s*:\s*'#([0-9a-f]{6})'", palette, MULTILINE)
    )
    tints = dict(findall(r"^\s*(\w+)\s*:\s*PALETTE\.(\w+)", palette, MULTILINE))

    sited = {}
    for family, entry in meta.items():
        emoji = entry["badge"]
        if tints.get(family) not in hues:
            fail(f"FAMILIES in palette.ts gives the {family} family no palette hue")
        if not (page := Path(f"site/pages/rules/{family}/index.md")).exists():
            fail(f"the {family} family has no rule-index page at {page}")
        described = (
            yaml(page)["description"]
            .removeprefix("Covers the ")
            .removesuffix(".")
        )
        sited[f"{emoji} {family}"] = (
            hues[tints[family]],
            None if family == "docs" else described[:1].upper() + described[1:]
        )
    if not sited:
        fail(f"FAMILY_META in {registries} declares no family")
    return sited


def filled(entry: dict, template: str) -> str:
    """
    Fills each `${{ matrix.<key> }}` expression in `template` with the value
    `entry` gives that key, or with nothing where `entry` gives none, and
    strips the whitespace around the result.
    """
    return sub(
        r"\$\{\{\s*matrix\.([\w-]+)\s*\}\}",
        lambda match: entry.get(match[1], ""),
        template
    ).strip()


def filters() -> int:
    """
    Reports every file the earlier checks recorded in `READ` that no set
    of checks running the audit is chosen by, since a pull request touching
    only that file would run no audit.
    """
    lists   = selections()
    audited = [
        lists[job]
        for path, flow in pull_request_workflows()
        for job, spec in flow["jobs"].items()
        if job in lists
        if any(
            "repo:audit" in report.runs
            for report in (
                reported(Path(spec["uses"][2:])) if "uses" in spec
                else reported(path, job)
            )
        )
    ]

    return flagged(
        findings = [
            (
                {
                    path for path in READ
                    if not any(filtered(path, paths) for paths in audited)
                },
                "no set of checks running the audit is chosen by files it reads"
            )
        ]
    )


def flagged(findings: list[tuple[set | list, str]]) -> int:
    """
    Emits an error annotation for every nonempty collection in `findings`,
    listing it sorted after its message, and returns 1 when any is nonempty.
    """
    failed = 0
    for found, message in findings:
        if found:
            annotate(f"{message}: {sorted(found)}")
            failed = 1
    return failed


def forms() -> int:
    """
    Reports every release number an issue template carries, which a version
    bump leaves stale, locating each to its file and line.
    """
    return located(
        findings = [
            (
                f"the release number {release!r} goes stale at the next version bump",
                path, line
            )
            for path, _ in templates()
            for line, text in enumerate(read(path).splitlines(), 1)
            for release in findall(r"(?<!\d)\d+\.\d+\.\d+(?!\d)", text)
        ]
    )


def gates() -> int:
    """
    Reports every check the `main` ruleset requires that no pull-request
    workflow ends on, a pull-request workflow ending on a job whose name
    the ruleset does not require, a required name more than one workflow
    ends on, a trigger filtering on paths, which reports no check for a pull
    request it leaves out, a final job that does not wait on every other
    job, and a final job that keeps a required name on a draft or whose `if`
    is not `ALWAYS`, where its skip reads as a pass. A job with no `name`
    reports under its key.
    """
    required = {
        check["context"]
        for rule in json_loads(read(".github/rulesets/main.json"))["rules"]
        if rule["type"] == "required_status_checks"
        for check in rule["parameters"]["required_status_checks"]
    }

    ended  = []
    failed = 0
    for path, flow in pull_request_workflows():
        *others, (job, gate) = flow["jobs"].items()
        name                 = gate.get("name", job)
        guarded              = fullmatch(BRIEF, name)
        kept                 = guarded[2] if guarded else name
        ended.append(reports := guarded[1] if guarded else name)
        waits  = gate.get("needs", [])
        waited = {waits} if isinstance(waits, str) else set(waits)
        for broken, message in (
            (
                reports not in required,
                f"the workflow ends on {reports!r}, which main.json omits"
            ),
            (
                not guarded or kept in required,
                f"the {job} job keeps the name {kept!r} on a draft"
            ),
            (
                waited != {other for other, _ in others},
                f"the {job} job does not wait on every other job"
            ),
            (
                gate.get("if") != ALWAYS,
                f"the {job} job can be skipped, its if other than {ALWAYS!r}"
            ),
            (
                {"paths", "paths-ignore"} & events(flow)["pull_request"].keys(),
                "the pull_request trigger filters on paths"
            )
        ):
            if broken:
                annotate(file=path, message=message)
                failed = 1

    return failed | flagged(
        findings = [
            (
                required - set(ended),
                "main.json requires checks no pull-request workflow ends on"
            ),
            (
                repeated(ended),
                "more than one pull-request workflow ends on a required check"
            )
        ]
    )


def hashed_paths(action: str) -> list[str]:
    """
    Reads the file paths listed in the `action` manifest's `hashFiles` call.
    """
    return findall(
        r"'([^']+)'",
        matched(
            message = f"no hashFiles call in {action}/action.yml",
            path    = manifest(action),
            pattern = r"hashFiles\(([^)]*)\)"
        )
    )


def ignored(path: str) -> bool:
    """
    Checks whether git ignores the untracked `path`, reading the rules mise
    reads for `!@gitignore`, which leave out `core.excludesFile`.
    """
    command = ["git", "-c", "core.excludesFile=", "check-ignore", "--quiet", path]
    return run(command).returncode == 0


def inputs() -> int:
    """
    Reports every git-ignored task output that a task's `sources`, each
    `@group:` reference expanded in place by mise, leave out through
    `!@gitignore` after selecting, which leaves that task fresh after the
    output changes. An output is left out of the report where its writing
    task declares sources and is one the reading task depends on, since mise
    runs every task depending on a task with sources that ran.
    """
    listed  = tasks_listed()
    outputs = task_outputs()
    return flagged(
        findings = [
            (
                {
                    f"{name}: {output}"
                    for name, task in listed.items()
                    if isinstance(sources := task.get("sources"), list)
                    if "!@gitignore" in sources
                    for entries in [
                        [
                            each if each == "!@gitignore" else rooted(task["dir"], each)
                            for each in sources
                        ]
                    ]
                    for output, writer in outputs.items()
                    if leaves_out(entries, output)
                    if writer not in swept([name]) or not listed[writer].get("sources")
                    if ignored(output)
                },
                "tasks whose sources leave out a git-ignored task output they select"
            )
        ]
    )


def invoked(text: str) -> list[str]:
    """
    Collects every task a `mise run` in `text` names.
    """
    return findall(RUN + r"([\w:-]+)", text)


def labels() -> int:
    """
    Reports every drift between the label registry at `.github/labels.toml`
    and the files naming its labels, covering a label `release.yml` or an
    issue template names that the registry lacks, a registry label in no
    release-notes category or in more than one, a row of the label table in
    `CONTRIBUTING.md` that names or describes a label differently once its
    backticks are dropped, and a color that is not six lowercase hex digits
    or that two labels share.
    """
    registry = toml(".github/labels.toml")["labels"]
    colors   = [label["color"] for label in registry.values()]
    sited    = families()
    named    = [
        label
        for category in yaml(".github/release.yml")["changelog"]["categories"]
        for label in category["labels"]
        if label != "*"
    ]

    failed = 0
    for path, form in templates():
        if isinstance(applied := form.get("labels") or [], str):
            applied = applied.split(",")
        if unknown := sorted({label.strip() for label in applied} - registry.keys()):
            annotate(
                file    = path,
                message = f"the template applies labels the registry lacks: {unknown}"
            )
            failed = 1

    return failed | flagged(
        findings = [
            (
                set(named) - registry.keys(),
                "release.yml names labels the registry lacks"
            ),
            (
                registry.keys() - set(named),
                "registry labels in no release.yml category"
            ),
            (repeated(named), "labels in more than one release.yml category"),
            (
                {tuple(cell.replace("`", "") for cell in row) for row in table("Label")}
                ^ {(name, label["description"]) for name, label in registry.items()},
                "CONTRIBUTING.md label rows that differ from the registry"
            ),
            (
                [color for color in colors if not fullmatch("[0-9a-f]{6}", color)],
                "label colors that are not six lowercase hex digits"
            ),
            (repeated(colors), "label colors more than one label shares"),
            (
                [
                    name for name, (color, _) in sited.items()
                    if registry.get(name, {}).get("color") != color
                ],
                "family labels whose color differs from the docs site's palette"
            ),
            (
                [
                    name for name, (_, described) in sited.items()
                    if described
                    if registry.get(name, {}).get("description") != described
                ],
                "family labels whose description differs from their rule-index page"
            )
        ]
    )


def leaves_out(entries: list[str], output: str) -> bool:
    """
    Checks whether the `sources` patterns `entries` select files the
    `output` glob names, through an entry selecting it or a narrower
    one ahead of the last `!@gitignore`, while the entries after that
    `!@gitignore` leave part of it unselected.
    """
    cut  = len(entries) - entries[::-1].index("!@gitignore")
    kept = ["!**" if each == "!@gitignore" else each for each in entries]
    return not filtered(output, kept) and (
        filtered(output, entries)
        or any(
            filtered(entry, [output])
            for entry in entries[:cut]
            if not entry.startswith("!")
        )
    )


def lined(path: Path, *patterns: str) -> int:
    """
    Finds the line on which the first of `patterns` to match the file at
    `path` opens its match, or else the first line.
    """
    text  = read(path)
    found = next(filter(None, (search(pattern, text) for pattern in patterns)), None)
    return text.count("\n", 0, found.start() if found else 0) + 1


def located(findings: list[tuple[str, Path, int]]) -> int:
    """
    Emits an error annotation for every finding, a message beside the file
    and line it names, and returns 1 when there is any.
    """
    for message, path, line in findings:
        annotate(message, file = path, line = line)
    return int(bool(findings))


def main() -> int:
    """
    Runs every check, each whether or not an earlier one fails, and returns
    1 when any fails.
    """
    return (
        parity()
        | exact()
        | labels()
        | forms()
        | manifests()
        | privileges()
        | triggers()
        | patterns()
        | inputs()
        | stamps()
        | caches()
        | gates()
        | drafts()
        | checks()
        | tasks()
        | scripts()
        | suffixes()
        | filters()
    )


def major_minor(value: str) -> str:
    """
    Extracts `<major>.<minor>` from any string carrying a SemVer head.
    """
    return extract(f"cannot parse major.minor from {value!r}", r"(\d+\.\d+)", value)


def manifest(action: str) -> str:
    """
    Builds the path of the `action` composite action's manifest.
    """
    return f".github/actions/{action}/action.yml"


def manifests() -> int:
    """
    Reports every YAML anchor in a composite action manifest, which the
    runner's manifest parser rejects before any step runs.
    """
    return located(
        findings = [
            (
                f"the runner rejects the YAML anchor {token.value!r} in a manifest",
                path,
                token.start_mark.line + 1
            )
            for path in sorted(Path(".github/actions").glob("*/action.y*ml"))
            for token in scan(read(path))
            if isinstance(token, AnchorToken)
        ]
    )


def matched(message: str, path: str, pattern: str) -> str:
    """
    Finds the first capture of `pattern` in the file at `path`.
    """
    return extract(message, pattern, read(path))


def member_pins(cargo: dict) -> list[tuple[str, list[str], list[str]]]:
    """
    Builds one parity pair per list that restates the workspace members,
    comparing the manifests that list names against the ones the members
    own.
    """
    owned = sorted(f"{name}/Cargo.toml" for name in cargo["workspace"]["members"])
    return [
        (f"Cargo.toml members ↔ {home}", owned, cargo_manifests(paths))
        for home, paths in [
            (".github/workflows/warm.yml path filter", workflow_paths("push", "warm")),
            ("lock:sync sources", task_paths("lock:sync", "sources"))
        ]
    ]


def misdirected(script: Path) -> bool:
    """
    Checks whether a copy of `script` in a scratch tree hands its
    stand-in target an argument other than as given, one holding
    a space included, runs a target other than the scratch tree's
    `site/node_modules/.bin/<tool>` once both paths are resolved, or runs
    past ten seconds, the script reaching its root as `.mise/bin/../..`.
    A copy that runs past ten seconds is killed along with every process
    it started.
    """
    arguments = ["two words", "one", ""]
    with TemporaryDirectory() as scratch:
        copy   = Path(scratch, ".mise/bin", script.name)
        target = Path(scratch, "site/node_modules/.bin", script.name)
        for path, body in [
            (copy,   script.read_bytes()),
            (target, b'#!/bin/sh\nprintf \'%s\\n\' "$0" "$@"\n')
        ]:
            path.parent.mkdir(parents=True)
            path.write_bytes(body)
            path.chmod(0o755)
        with Popen(
            [copy, *arguments],
            process_group = 0,
            stderr        = DEVNULL,
            stdin         = DEVNULL,
            stdout        = PIPE,
            text          = True
        ) as process:
            try:
                printed = process.communicate(timeout=10)[0]
            except TimeoutExpired:
                killpg(process.pid, SIGKILL)
                return True
        ran, *received = printed.splitlines() or [""]
        return received != arguments or Path(ran).resolve() != target.resolve()


def mise_json(*args: str) -> dict | list:
    """
    Parses the report mise prints for the `args` subcommand run with
    `--json`, failing when the subcommand prints none.
    """
    report = run(["mise", *args, "--json"], capture_output=True, text=True)
    if not report.stdout:
        fail(report.stderr.strip() or f"mise {' '.join(args)} wrote no report")
    return json_loads(report.stdout)


def mise_pins(config: dict) -> dict[str, str]:
    """
    Maps each tool `.mise/config.toml` declares to the version it pins, read
    off the `version` key where the entry is a table.
    """
    return {
        tool: spec["version"] if isinstance(spec, dict) else spec
        for tool, spec in config["tools"].items()
    }


def opening(key: str, path: Path) -> int:
    """
    Finds the line on which the workflow at `path` opens the two-space
    indented `key`, a job under `jobs` or a trigger under `on`, or else the
    line opening `on` where the trigger is a bare name or a list entry.
    """
    return lined(path, rf"(?m)^  {escape(key)}\s*:", r"(?m)^on\s*:")


def override_pins(package: dict) -> list[tuple[str, str, str]]:
    """
    Builds one parity pair per `overrides` entry the manifest also pins as a
    `devDependencies` entry, leaving an override of an undeclared transitive
    alone.
    """
    return [
        (
            f"site/package.json {name} override ↔ its devDependency pin",
            version,
            package["devDependencies"][name]
        )
        for name, version in package.get("overrides", {}).items()
        if name in package["devDependencies"]
    ]


def parity() -> int:
    """
    Reports every cross-config pin or shared declaration that has drifted
    from its pair.
    """
    failed = 0
    for label, left, right in parity_pairs():
        if left != right:
            annotate(f"parity mismatch in {label}: {left!r} vs {right!r}")
            failed = 1
    return failed


def parity_pairs() -> list[tuple[str, str | list[str], str | list[str]]]:
    """
    Collects each pair of cross-config pins or shared declarations `parity`
    compares, beside the label it reports a mismatch under.
    """
    cargo   = toml("Cargo.toml")
    package = json_loads(read("site/package.json"))
    pins    = mise_pins(toml(".mise/config.toml"))
    proofs  = proof_rows()
    rust    = cargo["workspace"]["package"]["rust-version"]

    return [
        (
            "README.md Rust badge ↔ Cargo.toml rust-version",
            badge("rust.svg"),
            major_minor(rust)
        ),
        (
            "Cargo.toml rust-version ↔ .mise/config.toml rust pin",
            major_minor(rust),
            major_minor(pins["rust"])
        ),
        (
            "README.md Python badge ↔ crate/pyproject.toml requires-python",
            badge("python.svg"),
            major_minor(toml("crate/pyproject.toml")["project"]["requires-python"])
        ),
        (
            ".mise/config.toml maturin pin ↔ build-wheel action maturin-version",
            pins["maturin"],
            action_pin("build-wheel", "maturin-version")
        ),
        (
            ".mise/config.toml maturin pin ↔ crate/pyproject.toml build requirement",
            pins["maturin"],
            build_requirement("maturin")
        ),
        (
            ".mise/config.toml ruff pin ↔ crate/Cargo.toml ruff release",
            pins["ruff"],
            toml("crate/Cargo.toml")["package"]["metadata"]["ruff"]["release"]
        ),
        (
            ".mise/config.toml wasm-bindgen pin ↔ Cargo.lock wasm-bindgen",
            pins["github:wasm-bindgen/wasm-bindgen"],
            cargo_lock_version("wasm-bindgen")
        ),
        (
            "lock:check sources ↔ lock:sync sources and outputs",
            task_paths("lock:check", "sources"),
            task_paths("lock:sync", "sources", "outputs")
        ),
        (
            "site:test sources ↔ site:press sources",
            task_paths("site:test", "sources"),
            task_paths("site:press", "sources")
        ),
        (
            "wasm:pack sources ↔ restore-wasm hashFiles paths",
            task_paths("wasm:pack", "sources"),
            sorted(hashed_paths("restore-wasm"))
        ),
        (
            "PROOF_TARGETS ↔ the rust:proof binaries the workflows name",
            sorted(
                matched(
                    message = ".mise/lib/workspace.bash declares no PROOF_TARGETS",
                    path    = ".mise/lib/workspace.bash",
                    pattern = r"(?m)^PROOF_TARGETS=\((.*)\)$"
                ).split()
            ),
            sorted(binary for _, binaries in proofs for binary in binaries)
        ),
        (
            "each 🥃 Proof row's name ↔ the rust:proof binaries it runs",
            [name for name, _ in proofs],
            [
                " · ".join(["🥃 Proof", *(binary.title() for binary in binaries)])
                for _, binaries in proofs
            ]
        ),
        *action_pins(),
        *member_pins(cargo),
        *override_pins(package),
        *patch_pins(package),
        *sweep_pairs()
    ]


def parsed(folder: str, *patterns: str) -> list[tuple[Path, dict]]:
    """
    Collects every file in `folder` matching one of `patterns` beside its
    parsed YAML, sorted by path.
    """
    return [
        (path, yaml(path))
        for path in sorted(chain.from_iterable(map(Path(folder).glob, patterns)))
    ]


def patch_pins(package: dict) -> list[tuple[str, str, str]]:
    """
    Builds one parity pair per `patchedDependencies` key, matching the
    version the key targets against the version the manifest pins for that
    package.
    """
    pairs = []
    for key in package.get("patchedDependencies", {}):
        name, _, version = key.rpartition("@")
        if (pinned := package["devDependencies"].get(name)) is None:
            fail(f"no site/package.json devDependency named {name!r}")
        pairs.append(
            (
                f"site/package.json {name} patch key ↔ its devDependency pin",
                version, pinned
            )
        )
    return pairs


def patterns() -> int:
    """
    Reports every `sources` pattern a task declares and every `paths` entry
    a workflow trigger filters on that selects no tracked file, which is
    what a retired file leaves behind in each list still naming it. A `!`
    entry excludes files rather than selecting them, and an entry naming a
    task's `outputs` selects the untracked files that task writes, so both
    are left out.
    """
    files, outputs = tracked(), task_outputs()
    return flagged(
        findings = [
            (
                {
                    f"{name}: {entry}"
                    for name, task in tasks_listed().items()
                    if isinstance(task.get("sources"), list)
                    for entry in task_paths(name, "sources")
                    if not entry.startswith("!")
                    if entry not in outputs
                    if not tracked(entry)
                },
                "task sources selecting no tracked file"
            ),
            (
                {
                    f"{path.name} {event}: {entry}"
                    for path, flow in workflows()
                    for event, trigger in events(flow).items()
                    for entry in trigger.get("paths", [])
                    if not entry.startswith("!")
                    if not any(filtered(file, [entry]) for file in files)
                },
                "workflow paths selecting no tracked file"
            ),
            (
                {
                    f"{job}: {entry}"
                    for job, paths in selections().items()
                    for entry in paths
                    if not entry.startswith("!")
                    if not any(filtered(file, [entry]) for file in files)
                },
                "checks.toml paths selecting no tracked file"
            )
        ]
    )


def planned(flow: dict, matrix: str) -> list[dict]:
    """
    Lists the entries of the matrix the `matrix` expression reads off
    another job of `flow`, by running the step that sets that job's output.
    The step runs with every `GITHUB_` variable unset, so it prints the plan
    a run outside GitHub emits.
    """
    job, key   = referenced(matrix, "needs")
    planner    = flow["jobs"][job]
    step, line = referenced(planner["outputs"][key], "steps")
    command    = {each.get("id"): each.get("run") for each in planner["steps"]}[step]
    printed    = run(
        command,
        capture_output = True,
        env            = {
            name: value
            for name, value in environ.items()
            if not name.startswith("GITHUB_")
        },
        shell = True,
        text  = True
    )
    return json_loads(
        extract(
            message = f"{command} printed no {line} line: {printed.stderr.strip()}",
            pattern = rf"(?m)^{line}=(.*)$",
            text    = printed.stdout
        )
    )["include"]


def privileges() -> int:
    """
    Reports every job holding a write permission or an OIDC token whose
    steps restore a cache, since a tool restored from a cache runs unchecked
    beside that job's token, locating each to the line its key opens on. A
    step calling a composite in this repository restores a cache when one of
    the composite's own steps does.
    """
    return located(
        findings = [
            (
                f"the {name} job restores a cache while holding a write permission",
                path,
                opening(name, path)
            )
            for path, flow in workflows()
            for name, job in flow["jobs"].items()
            if writes(job.get("permissions", flow.get("permissions", {})))
            if any(map(restores, job.get("steps", [])))
        ]
    )


def proof_rows() -> list[tuple[str, list[str]]]:
    """
    Collects each check of a pull-request workflow whose steps name test
    binaries to `mise run rust:proof`, beside those binaries.
    """
    return [
        (report.name, binaries)
        for path, _ in pull_request_runs()
        for report in reported(path)
        if (
            binaries := [
                binary
                for named in findall(
                    RUN + r"rust:proof((?:[ \t]+\w+)+)",
                    report.script
                )
                for binary in named.split()
            ]
        )
    ]


def pull_request_runs() -> list[tuple[Path, dict]]:
    """
    Collects every workflow a pull request runs, meaning each one its event
    triggers and each one those call.
    """
    triggered = pull_request_workflows()
    called    = {
        Path(job["uses"][2:])
        for _, flow in triggered
        for job in flow.get("jobs", {}).values()
        if "uses" in job
    }
    return triggered + [(path, flow) for path, flow in workflows() if path in called]


def pull_request_workflows() -> list[tuple[Path, dict]]:
    """
    Collects every workflow a `pull_request` event triggers beside its
    parsed mapping.
    """
    return [
        (path, flow)
        for path, flow in workflows()
        if "pull_request" in events(flow)
    ]


def quoted(cell: str) -> list[str]:
    """
    Extracts every backticked span in a table `cell`.
    """
    return findall(r"`([^`]+)`", cell)


def read(path: str | Path) -> str:
    """
    Reads the text of the file at `path`, recording the path in `READ` for
    `filters` to check.
    """
    READ.add(Path(path).as_posix())
    return Path(path).read_text(encoding="utf-8")


def reader_folders() -> set[str]:
    """
    Collects every folder a store is read from, meaning `.cache/<name>` for
    each literal name a tracked module under `site/.vitepress/lib/` passes
    to `cacheDirFrom`, each folder a `provision` task's script names under
    `$MISE_PROJECT_ROOT`, and each task's `outputs` entry cut before its
    first glob segment.
    """
    return {
        *(
            f".cache/{name}"
            for module in tracked("site/.vitepress/lib/**/*.ts")
            for name in findall(r"\bcacheDirFrom\([^,]+, '([^']+)'\)", read(module))
        ),
        *(
            folder
            for name, task in tasks_listed().items()
            if name.rpartition(":")[2] == "provision"
            for folder in findall(
                r'"\$MISE_PROJECT_ROOT/([^"]+)"',
                read(Path(task["file"]).relative_to(Path.cwd()))
            )
        ),
        *(sub(r"/[^/]*[*?\[].*", "", output) for output in task_outputs()),
        *(Path(output).parent.as_posix() for output in task_outputs())
    }


def referenced(expression: str, scope: str) -> list[str]:
    """
    Resolves the job or step under `scope` whose output an `expression` such
    as `needs.plan.outputs.matrix` reads, followed by the output's name.
    """
    return extract(
        message = f"no {scope} output in {expression!r}",
        pattern = rf"\b{scope}\.([\w-]+\.outputs\.[\w-]+)",
        text    = expression
    ).split(".outputs.")


def repeated(values: list[str]) -> set[str]:
    """
    Finds every value `values` holds more than once.
    """
    return {value for value, count in Counter(values).items() if count > 1}


@cache
def reported(path: Path, only: str | None = None) -> list[Report]:
    """
    Builds a `Report` for each check the jobs of the workflow at `path`
    report, or the job keyed `only`, leaving out a job that calls another
    workflow. A row covers a planned matrix's checks together, by naming one
    of them or the job name's text outside its matrix expressions.
    """
    flow    = yaml(path)
    reports = []
    for key, job in flow["jobs"].items():
        if "uses" in job or only not in (None, key):
            continue
        template = job.get("name", key)
        matrix   = job.get("strategy", {}).get("matrix")
        if isinstance(matrix, str):
            entries  = planned(flow, matrix)
            together = {filled(entry, template) for entry in [{}, *entries]} - {""}
        else:
            entries  = matrix["include"] if matrix else [{}]
            together = set()
        for entry in entries:
            name   = filled(entry, template)
            script = "\n".join(
                filled(entry, step.get("run", "")) for step in job.get("steps", [])
            )
            reports.append(
                Report(
                    covers = together or {name},
                    matrix = matrix is not None,
                    name   = name,
                    runs   = invoked(script),
                    script = script
                )
            )
    return reports


def reserved() -> set[str]:
    """
    Reads every command and command alias in the `Commands` section of `mise
    --help`, failing when the help lists none.
    """
    text = run(["mise", "--help"], capture_output=True, text=True).stdout
    if not (listed := search(r"(?ms)^Commands:\n(.*?)^\S", text)):
        fail("mise --help lists no commands")
    return {
        *findall(r"(?m)^  (\S+)", listed[1]),
        *chain.from_iterable(
            names.split(", ")
            for names in findall(r"\[aliases: ([^\]]+)\]", sub(r"\s+", " ", listed[1]))
        )
    }


def restores(step: dict, uncached: bool = False) -> bool:
    """
    Checks whether the `step` restores a cache, directly or through a step
    of a composite it calls from this repository by a `./` or `$/` path.
    A `jdx/mise-action` step restores nothing when it passes `cache` as
    `false`, or when it passes `inputs.cache` on as is or compared against
    `'false'` and `uncached` reports that the composite's caller passed
    `false`.
    """
    cache = step.get("with", {}).get("cache", "")
    if (uses := step.get("uses", "")).startswith(("./", "$/")):
        return any(
            restores(each, cache == "false")
            for each in yaml(f"{uses[2:]}/action.yml")["runs"].get("steps", [])
        )
    if (action := uses.partition("@")[0]) == "jdx/mise-action":
        forwarded = fullmatch(r"\$\{\{ inputs\.cache( != 'false')? \}\}", cache)
        return cache != "false" and not (uncached and forwarded)
    return action in CACHING


def rooted(base: str, entry: str) -> str:
    """
    Rewrites a `sources` or `outputs` entry, which mise resolves against the
    `base` directory, as a path relative to the project root, keeping any
    leading `!`.
    """
    bare = entry.removeprefix("!")
    return entry.replace(bare, Path(base, bare).relative_to(Path.cwd()).as_posix())


def scripts() -> int:
    """
    Reports every drift in the scripts under `.mise/bin`, covering a tool
    that `mise x` run from `site/` resolves to anything but its script, a
    docs-site script that hands its target an argument other than as given,
    runs a target other than `site/node_modules/.bin/<tool>`, or runs past
    ten seconds, a symlink among the scripts, a docs-site script differing
    byte for byte from the first, and a task or library under `.mise/`
    that runs `bunx`, `bun x`, or `npx`. Each script lands in `READ` for
    `filters` to check.
    """
    found    = list(map(Path, tracked(".mise/bin")))
    docs     = [path for path in found if path.name != "prose"]
    audit    = Path(__file__).resolve()
    first    = docs[0].read_bytes() if docs else b""
    tools    = {"prose", *(path.name for path in found)}
    fetchers = [
        (
            f"{each!r} can fetch a tool from the registry, so run the bare tool",
            path, number
        )
        for path in map(Path, tracked(".mise/tasks", ".mise/lib"))
        if path.is_file() and path.resolve() != audit
        for number, line in enumerate(read(path).splitlines(), 1)
        for each in findall(r"\b(?:bunx|bun x|npx)\b", line)
    ]
    READ.update(path.as_posix() for path in found)

    return located(fetchers) | flagged(
        findings = [
            (
                {path.as_posix() for path in found if path.is_symlink()},
                ".mise/bin scripts that are symlinks"
            ),
            (
                {path.as_posix() for path in docs if path.read_bytes() != first},
                "docs-site scripts that differ from the first"
            ),
            (
                {tool for tool in tools if shadowed(tool)},
                "tools `mise x` resolves from site/ to anything but their script"
            ),
            (
                {path.as_posix() for path in docs if misdirected(path)},
                (
                    "docs-site scripts that misdirect their target or arguments or run "
                    "past ten seconds"
                )
            )
        ]
    )


def selections() -> dict[str, list[str]]:
    """
    Reads the paths choosing each set of checks `checks.toml` declares, none
    in a tree without the file.
    """
    return toml(CHECKS) if Path(CHECKS).is_file() else {}


def shadowed(tool: str) -> bool:
    """
    Checks whether `mise x` run from `site/` resolves `tool` to anything but
    its script under `.mise/bin`.
    """
    printed = run(
        ["mise", "x", "--", "sh", "-c", f"command -v {tool}"],
        capture_output = True,
        cwd            = "site",
        text           = True
    ).stdout.strip()
    return Path(printed).resolve() != Path(".mise/bin", tool).resolve()


def stamps() -> int:
    """
    Reports every `actions/cache/restore` step bringing back a task's
    `outputs` that no later step in its list touches under that restore's
    `cache-hit`, which leaves mise reading the restored files as older than
    the checkout and running the task again.
    """
    outputs = task_outputs()
    lists   = [
        *(
            (path, yaml(path)["runs"].get("steps", []))
            for path in sorted(Path(".github/actions").glob("*/action.y*ml"))
        ),
        *(
            (path, job.get("steps", []))
            for path, flow in workflows()
            for job in flow["jobs"].values()
        )
    ]
    unstamped = set()
    for path, steps in lists:
        for index, step in enumerate(steps):
            if step.get("uses", "").partition("@")[0] != "actions/cache/restore":
                continue
            hit = f"steps.{step.get('id')}.outputs.cache-hit == 'true'"
            for restored in (
                step.get("with", {})
                    .get("path", "")
                    .split()
            ):
                held     = any(output.startswith(f"{restored}/") for output in outputs)
                stamping = any(
                    hit          in later.get("if", "")
                    and "touch"  in later.get("run", "")
                    and restored in later.get("run", "")
                    for later in steps[index + 1:]
                )
                if held and not stamping:
                    unstamped.add(f"{path}: {restored}")
    return flagged(
        findings = [
            (unstamped, "cache restores leaving task outputs older than the checkout")
        ]
    )


def suffixes() -> int:
    """
    Reports every tracked file without a `.py` suffix that carries a PEP 723
    `script` block or a shebang running `uv run --script`, since `py:lint`
    reads only the `.py` files git tracks. Each file the check reads lands
    in `READ` for `filters` to check.
    """
    texts = {
        path: Path(path).read_text(encoding="utf-8", errors="replace")
        for path in tracked()
        if not path.endswith(".py") and Path(path).is_file()
    }
    READ.update(texts)

    return flagged(
        findings = [
            (
                {
                    path for path, text in texts.items()
                    if search(UV_SHEBANG, text) or search(SCRIPT_BLOCK, text)
                },
                "tracked Python scripts without a .py suffix, which py:lint never reads"
            )
        ]
    )


def sweep_pairs() -> list[tuple[str, list[str], list[str]]]:
    """
    Builds the parity pairs holding `mise ci` to its statement in
    `CONTRIBUTING.md`, comparing the workflows the statement names
    against the workflows carrying those names, each task those workflows
    run against the ones `mise ci` reaches, and the dependencies of
    `site:upload` against the ones `mise ci` names. A task in the `gha`
    group runs only on GitHub and an upload is what the statement leaves
    out, so neither counts as a task the workflows run.
    """
    named = quoted(
        cell = matched(
            message = "CONTRIBUTING.md states nothing `mise ci` runs",
            path    = ".github/CONTRIBUTING.md",
            pattern = (
                r"`mise ci` runs what (.+) workflows run, "
                r"short of uploading coverage"
            )
        )
    )
    flows = [(path, flow) for path, flow in workflows() if flow.get("name") in named]
    sweep = [
        task
        for step in toml(".mise/tasks/repo/ci.toml")["repo:ci"]["run"]
        if isinstance(step, dict)
        for task in step.get("tasks", [step.get("task")])
    ]
    uploaded = dependencies("site:upload")
    ran      = {
        task
        for path, _ in flows
        for report in reported(path)
        for task in report.runs
        if not task.startswith("gha:") and not task.endswith(":upload")
    }

    return [
        (
            "CONTRIBUTING.md local sweep ↔ the workflows it names",
            sorted(named),
            sorted(flow["name"] for _, flow in flows)
        ),
        (
            "mise ci tasks ↔ the tasks its workflows run",
            sorted(ran),
            sorted(ran & swept(sweep))
        ),
        (
            "mise ci tasks ↔ site:upload dependencies",
            sorted(uploaded),
            sorted(task for task in sweep if task in uploaded)
        )
    ]


def swept(names: list[str]) -> set[str]:
    """
    Expands `names` with every task they depend on, directly or through
    another task.
    """
    listed   = tasks_listed()
    seen     = set(names)
    frontier = seen
    while frontier:
        frontier = {
            each
            for task in frontier & listed.keys()
            for each in dependencies(task)
        } - seen
        seen = seen | frontier
    return seen


def table(header: str) -> list[list[str]]:
    """
    Reads the cells of each body row of the `CONTRIBUTING.md` table whose
    first column is headed `header`.
    """
    body = matched(
        message = f"CONTRIBUTING.md has no table headed {header}",
        path    = ".github/CONTRIBUTING.md",
        pattern = rf"(?m)^\| \*\*{header}\*\* \|.*\n\|[-|]+\|\n((?:\|.*\|\n)+)"
    )
    return [
        [cell.strip() for cell in line.strip("|").split("|")]
        for line in body.splitlines()
    ]


def task_outputs() -> dict[str, str]:
    """
    Maps every `outputs` entry a task declares as a list, relative to the
    project root, to the name of that task.
    """
    return {
        rooted(task["dir"], entry): name
        for name, task in tasks_listed().items()
        if isinstance(task.get("outputs"), list)
        for entry in task["outputs"]
    }


def task_paths(task: str, *keys: str) -> list[str]:
    """
    Collects every path the `task` declares under `keys`, sorted and
    deduplicated, with every `@group:` reference expanded by mise.
    """
    spec = tasks_listed()[task]
    for key in keys:
        if not isinstance(spec.get(key), list):
            fail(f"no {key} declaration in the {task} task")
    return sorted({rooted(spec["dir"], entry) for key in keys for entry in spec[key]})


def tasks() -> int:
    """
    Reports every issue `mise tasks validate` finds across the task tree,
    such as an alias two tasks share or a dependency naming a task that does
    not exist, as an annotation at the issue's own severity, and every task
    alias matching a command `mise --help` lists as an error. Returns 1 when
    any issue is an error.
    """
    failed = 0
    for issue in mise_json("tasks", "validate")["issues"]:
        message = f"{issue['task']}: {issue['message']}"
        if details := issue.get("details"):
            message = f"{message} ({details})"
        annotate(message, level = issue["severity"])
        failed |= issue["severity"] == "error"
    commands = reserved()
    for task in mise_json("tasks", "ls", "--hidden"):
        name = task["name"]
        for alias in sorted(commands & {*task["aliases"]}):
            annotate(f"{name}: alias {alias!r} matches a command `mise --help` lists")
            failed = 1
    return failed


@cache
def tasks_listed() -> dict[str, dict]:
    """
    Reads every task `mise tasks ls --json` lists, keyed by name.
    """
    return {task["name"]: task for task in mise_json("tasks", "ls")}


def templates() -> list[tuple[Path, dict]]:
    """
    Collects every issue template beside its parsed form, which for a
    Markdown template is its frontmatter.
    """
    return parsed(".github/ISSUE_TEMPLATE", "*.y*ml", "*.md")


def toml(path: str | Path) -> dict:
    """
    Parses the TOML file at `path` into its mapping.
    """
    return loads(read(path))


def tracked(*paths: str) -> list[str]:
    """
    Lists every file git tracks that `paths` select as glob pathspecs, or
    every tracked file when no path is given.
    """
    listing = ["git", "--glob-pathspecs", "ls-files", "-z", *paths]
    return check_output(listing, text=True).split("\0")[:-1]


def triggers() -> int:
    """
    Reports every source the site build declares that a `deploy.yml` trigger
    omits, which leaves a pull request changing that source running no
    loader and a push changing it deploying nothing. It also reports every
    wasm source the `module.yml` push trigger omits, which leaves the cached
    module stale after a change to it, every filter of the `draft.yml` push
    trigger other than `branches: [main]`, which leaves a push to `main`
    writing no draft, and every project config file declaring a tool that
    `lock:sync` omits from its sources, which leaves `mise relock` skipping
    a pin change in that file.
    """
    root     = Path.cwd().resolve()
    declared = {
        path.relative_to(root).as_posix()
        for entry in mise_json("config", "ls")
        if entry["tools"]
        if (path := Path(entry["path"]).resolve()).is_relative_to(root)
    }
    draft_push = {"branches": None} | events(
        yaml(".github/workflows/draft.yml")
    ).get("push", {})
    return flagged(
        findings = [
            *(
                (
                    unfiltered(paths, task),
                    f"{home} paths omit sources {task} reads"
                )
                for paths, task, home in (
                    (
                        selections().get("deploy", []),
                        "site:press", "checks.toml deploy"
                    ),
                    (
                        workflow_paths("push", "deploy"),
                        "site:press", "deploy.yml push"
                    ),
                    (workflow_paths("push", "module"), "wasm:pack", "module.yml push")
                )
            ),
            (
                {f"{key}: {value}" for key, value in draft_push.items()}
                - {"branches: ['main']"},
                "draft.yml push filters other than branches [main]"
            ),
            (
                declared - set(task_paths("lock:sync", "sources")),
                "lock:sync sources omit a config file declaring a tool"
            )
        ]
    )


def unfiltered(paths: list[str], task: str) -> set[str]:
    """
    Finds every `sources` pattern of `task`, or of a task it depends on,
    that selects a tracked file the path filter `paths` does not, leaving
    out every file one of the task's own `!` patterns selects.
    """
    patterns = task_paths(task, "sources")
    excluded = {
        path
        for pattern in patterns
        if pattern.startswith("!")
        for path in tracked(pattern[1:])
    }
    return {
        pattern
        for pattern in patterns
        if not pattern.startswith("!")
        if not all(filtered(path, paths) for path in set(tracked(pattern)) - excluded)
    }.union(*(unfiltered(paths, name) for name in dependencies(task)))


def workflow_paths(event: str, name: str) -> list[str]:
    """
    Reads the paths the `name` workflow's `event` trigger filters on.
    """
    flow = yaml(f".github/workflows/{name}.yml")
    if (paths := events(flow).get(event, {}).get("paths")) is None:
        fail(f"no {event} paths filter in {name}.yml")
    return paths


def workflows() -> list[tuple[Path, dict]]:
    """
    Collects every workflow beside its parsed mapping.
    """
    return parsed(".github/workflows", "*.y*ml")


def writes(granted: dict | str) -> bool:
    """
    Checks whether the `granted` permissions, a mapping from scope to
    level or one level for every scope, grant write access to any scope,
    `id-token` included.
    """
    levels = granted.values() if isinstance(granted, dict) else [granted]
    return any("write" in level for level in levels)


def yaml(path: str | Path) -> dict:
    """
    Reads the first YAML document in the file at `path`, every scalar in it
    read as a string, which for a Markdown file is its frontmatter.
    """
    return next(load_all(read(path), Loader=BaseLoader))


if __name__ == "__main__":

    raise SystemExit(main())
