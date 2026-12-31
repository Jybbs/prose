#!/usr/bin/env -S uv run --script
# MISE description="Emit the matrix for the wheel build or the corpus subset probe"
# /// script
# requires-python = ">=3.11"
# dependencies = ["pyyaml==6.0.5"]
# ///
"""
Plans a workflow run, emitting the matrix its jobs fan out over.

Bare, plans a wheel run, emitting `wheels=false` where `alters_wheels` finds
a pull request can change no wheel and `wheels=true` otherwise, reading
`GITHUB_EVENT_NAME`, plus `PARENT` on a pull request. On a tag run, exits
nonzero with an `::error::` unless `crate/Cargo.toml` carries the tag's
version. Reads `.github/scripts/platforms.toml`, keeps the entries that
carry a `runner` (every wheel row does, the sdist row does not), drops
the fields no matrix row consumes (`label`, `pattern`, `smoke`), and emits
`matrix=<json>`, `cached=<json>` holding the rows marked `cached`, whose
`mbx` caches the Warm workflow saves, and `smoke=wheels-<name>`, naming the
artifact the release validate job installs.

With `checks`, chooses the sets of checks a run of `ci.yml` takes, emitting
`true` or `false` under the job id of each. A pull request takes a set where
its paths select a changed file, read from `.github/scripts/checks.toml`
and, for the corpus sweep, from that workflow's push trigger. Every
other event takes `check` alone. A run taking `check` without `deploy`
takes `browser` as well, the smoke test of the web module, which a
run taking `deploy` leaves to that workflow's own `browser` job. Reads
`GITHUB_EVENT_NAME`, plus `PARENT` on a pull request.

With `corpus`, plans the subset probe. Reads `GITHUB_EVENT_NAME`, plus
`PARENT` on a pull request alone. The full probe is one row per rule
family, each row carrying that family's rules. Every event other than a
pull request runs it, and so does a pull request whose watched changes reach
outside a registered rule's module. When every watched change sits under
`crate/src/rules/<module>/` instead, the probe narrows to one row per family
those rules belong to, scoped through `PROSE_SETTLE_RULES`. A row is named
by its family's badge and label, read off the docs site's `FAMILY_META`,
with membership read off the rule pages under `site/pages/rules/<family>/`.

Lines land in `$GITHUB_OUTPUT` when it is set, stdout otherwise.
"""

from fnmatch    import fnmatch
from json       import dumps, loads as from_json
from os         import environ
from pathlib    import Path
from re         import escape, fullmatch, sub
from subprocess import check_output, run
from sys        import argv
from tomllib    import loads
from yaml       import BaseLoader, load


def alters_wheels() -> bool:
    """
    Checks whether the run can change a wheel. Every event other than a pull
    request can. A pull request can where it changes a file the `release`
    paths of `.github/scripts/checks.toml` select beside the mise config and
    lockfile, or changes what `pins` reads from those two.
    """
    if environ.get("GITHUB_EVENT_NAME") != "pull_request":
        return True

    lists  = loads(Path(".github/scripts/checks.toml").read_text(encoding="utf-8"))
    held   = [p for p in changed() if filtered(p, lists["release"])]
    merged = pins("HEAD")
    return any(p not in merged for p in held) or merged != pins(environ["PARENT"])


def badges() -> dict[str, tuple[str, str]]:
    """
    Maps each family to its badge and label, read off `FAMILY_META` in the
    docs site's shared registry.
    """
    path = Path("site/.vitepress/lib/shared/families.json")
    return {
        family: (entry["badge"], entry["label"])
        for family, entry in from_json(path.read_text(encoding="utf-8")).items()
    }


def changed() -> list[str]:
    """
    Lists the paths the checked-out merge changes against `PARENT` on a pull
    request, and none on any other event.
    """
    if environ.get("GITHUB_EVENT_NAME") != "pull_request":
        return []

    parent = environ["PARENT"]
    run(["git", "fetch", "--depth=1", "-q", "origin", parent], check=True)
    listing = ["git", "diff", "--name-only", "--no-renames", "-z", parent, "HEAD"]
    return check_output(listing, text=True).split("\0")[:-1]


def checks():
    """
    Emits, for each set of checks `ci.yml` calls on, whether this run takes
    it. The `browser` set follows from the others, taken wherever the run
    takes `check` and leaves out `deploy`, whose own `browser` job runs the
    same smoke test.
    """
    lists = loads(Path(".github/scripts/checks.toml").read_text(encoding="utf-8"))
    lists["corpus"] = watched()
    paths           = changed()
    chosen          = (
        {job for job, globs in lists.items() if any(filtered(p, globs) for p in paths)}
        if environ.get("GITHUB_EVENT_NAME") == "pull_request"
        else {"check"}
    )
    taken = {job: job in chosen for job in lists} | {
        "browser": "check" in chosen and "deploy" not in chosen
    }
    emit(*(f"{job}={'true' if taken[job] else 'false'}" for job in sorted(taken)))


def corpus():
    """
    Emits the subset probe's matrix, one row per rule family, scoped to
    the rules a pull request touches or carrying the whole family. A run
    carrying whole families partitions the rules, so each row claims the
    pairs its own family opens, the row holding the first rule declaring
    `PRESERVES_TREE` claims the run of every such rule together, and nothing
    is probed twice.
    """
    slugs   = scoped(changed())
    meta    = badges()
    catalog = families()
    rows    = []

    if unnamed := catalog.keys() - meta.keys():
        raise SystemExit(
            f"::error::FAMILY_META carries no badge for {', '.join(sorted(unnamed))}"
        )

    for family, members in catalog.items():
        held = [slug for slug in members if slug in slugs] if slugs else members
        if held:
            badge, label = meta[family]
            rows.append(
                {
                    "label" : f"{badge} Subsets · {label}",
                    "pairs" : "touching" if slugs else "owned",
                    "rules" : " ".join(held)
                }
            )
    emit(matrix(rows))


def emit(*lines: str):
    """
    Appends `lines` to `$GITHUB_OUTPUT`, or prints them when it is unset.
    """
    if path := environ.get("GITHUB_OUTPUT"):
        with open(path, "a", encoding="utf-8") as f:
            print(*lines, file=f, sep="\n")
    else:
        print(*lines, sep="\n")


def families() -> dict[str, list[str]]:
    """
    Maps each rule family to its registered slugs, read off the rule pages
    under `site/pages/rules/<family>/`, failing on a registered rule no
    page places.
    """
    known = set(registry().values())
    pages = {
        d.name: sorted(p.stem for p in d.glob("*.md") if p.stem in known)
        for d in sorted(Path("site/pages/rules").iterdir()) if d.is_dir()
    }
    if unplaced := known - {slug for slugs in pages.values() for slug in slugs}:
        raise SystemExit(
            "::error::no page under site/pages/rules/<family>/ places "
            f"{', '.join(sorted(unplaced))}"
        )
    return {family: slugs for family, slugs in pages.items() if slugs}


def filtered(path: str, patterns: list[str]) -> bool:
    """
    Checks whether a GitHub `paths` filter made of `patterns` selects
    `path`, the last pattern to match it deciding. A `**` matches across `/`
    and a `**/` matches zero or more whole directories, whereas `*` never
    matches `/`. A `?` takes the character before it zero or one times, a
    `+` one or more times, and a `[]` matches one letter or digit it lists
    or spans.
    """
    selected = False
    for pattern in patterns:
        glob = sub(
            r"\\\[((?:\\-|[0-9A-Za-z])+)\\\]",
            lambda match: f"[{match[1]}]".replace(r"\-", "-"),
            (
                escape(pattern.removeprefix("!"))
                .replace(r"\*\*/", "\1")
                .replace(r"\*\*", "\0")
                .replace(r"\*", "[^/]*")
                .replace(r"\?", "?")
                .replace(r"\+", "+")
                .replace("\1", "(?:.*/)?")
                .replace("\0", ".*")
            )
        )
        if fullmatch(glob, path):
            selected = not pattern.startswith("!")
    return selected


def matrix(rows: list[dict], key: str = "matrix") -> str:
    """
    Encodes `rows` as the `<key>=<json>` line a workflow fans out over.
    """
    return f"{key}={dumps({'include': rows}, ensure_ascii=False)}"


def pins(ref: str) -> dict[str, dict]:
    """
    Reads what a wheel build takes from the mise config and lockfile at
    `ref`, meaning the pin of each tool the build installs or runs, and the
    config's `[env]`, `[settings]`, `[tool_config]`, and `min_version`.

    Returns:
        Each file's share, keyed by its path.
    """
    config, lock = ".mise/config.toml", ".mise/mise.lock"
    tools        = ("maturin", "mr-boxington", "python", "rust", "uv")
    read         = {
        path: loads(check_output(["git", "show", f"{ref}:{path}"], encoding="utf-8"))
        for path in (config, lock)
    }
    return {
        config : {
            **{key: read[config].get(key) for key in (
                "env", "min_version", "settings", "tool_config"
            )},
            "tools": {name: read[config]["tools"].get(name) for name in tools}
        },
        lock   : {name: read[lock]["tools"].get(name) for name in tools}
    }


def registry() -> dict[str, str]:
    """
    Maps each rule module directory to its slug, the directory's name with
    `_` read as `-`.
    """
    return {
        d.name: d.name.replace("_", "-")
        for d in Path("crate/src/rules").iterdir() if d.is_dir()
    }


def scoped(paths: list[str]) -> list[str]:
    """
    Collects the slugs of the rule modules `paths` touch, empty when a path
    the corpus workflow watches sits outside a registered rule's module.
    """
    globs   = watched()
    modules = registry()
    slugs   = set()
    for path in paths:
        if not any(fnmatch(path, glob) for glob in globs):
            continue
        match path.split("/"):
            case ["crate", "src", "rules", module, _, *_] if module in modules:
                slugs.add(modules[module])
            case _: return []
    return sorted(slugs)


def verify_tag():
    """
    Exits nonzero when a tag run's `crate/Cargo.toml` disagrees with the
    tag.
    """
    if environ.get("GITHUB_REF_TYPE") != "tag":
        return

    expected = environ["GITHUB_REF_NAME"]
    actual   = loads(Path("crate/Cargo.toml").read_text())["package"]["version"]

    if actual != expected:
        raise SystemExit(
            f"::error::crate/Cargo.toml version mismatch: "
            f"expected {expected}, got {actual}"
        )


def watched() -> list[str]:
    """
    Reads the path globs the corpus workflow's push trigger filters on.
    """
    text = Path(".github/workflows/corpus.yml").read_text(encoding="utf-8")
    return load(text, Loader=BaseLoader)["on"]["push"]["paths"]


def wheels():
    """
    Verifies a tagged release and emits the wheel build matrix, then the
    rows of it whose cache the Warm workflow saves.
    """
    verify_tag()

    platforms = loads(Path(".github/scripts/platforms.toml").read_text())["platforms"]
    include   = [
        {k: v for k, v in p.items() if k not in {"label", "pattern", "smoke"}}
        for p in platforms if "runner" in p
    ]
    smoke = next(p["name"] for p in platforms if p.get("smoke"))

    emit(
        matrix(include),
        matrix([row for row in include if row.get("cached")], "cached"),
        f"smoke=wheels-{smoke}",
        f"wheels={dumps(alters_wheels())}"
    )


if __name__ == "__main__":

    {"checks": checks, "corpus": corpus}.get("".join(argv[1:]), wheels)()
