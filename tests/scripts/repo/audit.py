"""
Pins how `repo:audit` reads a GitHub `paths` filter, the `sources` patterns
it finds a filter leaving out across a task and the tasks it depends on,
and the trigger it reports for each. Also pins that a run reaches every
check, the trigger keys it reads off a workflow, the git-ignored outputs
`inputs` reports each task's sources leaving out, the label `parity` reports
a pin under once either side of its pair drifts, the annotation a `fail`
in a helper of `parity` stops the audit on, the task source and workflow
path entries `patterns` reports for selecting no tracked file, the cache
restores `stamps` reports for leaving a task's outputs unstamped, the cache
steps of `deploy.yml` and its composites `caches` reports for saving on a
pull request, restoring under a prefix of no key, or caching a folder no
site module or task reads, the `site/package.json` ranges `exact` reports by
package, and the triggers and jobs `drafts` reports for running on a draft
pull request.
"""

from collections.abc   import Callable
from inspect           import isfunction, signature
from json              import dumps
from pathlib           import Path
from pytest            import CaptureFixture, MonkeyPatch, fixture, mark, param, raises
from pytest_subprocess import FakeProcess
from re                import findall, sub
from types             import ModuleType

ALL_MISSING = "['opened', 'ready_for_review', 'reopened', 'synchronize']"
ALWAYS      = "${{ always() && !github.event.pull_request.draft }}"
COVERING    = ["Cargo.lock", "site/**", "wasm/**"]
DEBS        = ".github/actions/restore-debs/action.yml"
DEPLOY      = ".github/workflows/deploy.yml"
FILTERED    = (
    "::error file=.github/workflows/ci.yml::the pull_request trigger filters on "
    "paths\n"
)
GATE = (
    "${{ github.event_name == 'pull_request' && !github.event.pull_request.draft && "
    "'Brief' || 'Summary' }}"
)
GUARD    = "${{ !github.event.pull_request.draft }}"
LEFT_OUT = (
    "::error::tasks whose sources leave out a git-ignored task output they select: "
    "['site:typecheck: site/public/wasm/*']\n"
)
LEFT_OUT_BAKE = LEFT_OUT.replace("public/wasm/*", "node_modules/.bun.lock")
LIVE          = ["{root}/Cargo.lock", "{root}/wasm/**"]
OMITTING      = ["Cargo.lock", "site/**"]
PROVISION     = ".mise/tasks/site/provision"
TYPES         = "[opened, synchronize, reopened, ready_for_review]"
UNGUARDED     = (
    "saves under an if other than the pull_request guard, alone or joined by &&\n"
)
UNREAD = "a folder no site module or task reads\n"
WHEEL  = ".github/actions/build-wheel/action.yml"

DRIFTS = {
    ".mise/config.toml maturin pin ↔ build-wheel action maturin-version": [
        (".mise/config.toml", "1.16.0", "1.15.0"),
        (WHEEL, "v1.16.0", "v1.15.0")
    ],

    ".mise/config.toml maturin pin ↔ crate/pyproject.toml build requirement": [
        (".mise/config.toml", "1.16.0", "1.15.0"),
        ("crate/pyproject.toml", "maturin==1.16.0", "maturin==1.15.0")
    ],

    ".mise/config.toml ruff pin ↔ crate/Cargo.toml ruff release": [
        (".mise/config.toml", "0.17.3", "0.17.2"),
        ("crate/Cargo.toml", "0.17.3", "0.17.2")
    ],

    ".mise/config.toml wasm-bindgen pin ↔ Cargo.lock wasm-bindgen": [
        (".mise/config.toml", "0.2.130", "0.2.129"),
        ("Cargo.lock", "0.2.130", "0.2.129")
    ],

    "CONTRIBUTING.md local sweep ↔ the workflows it names": [
        (".github/CONTRIBUTING.md", "`🪻 Deploy`", "`🪻 Docs`"),
        (".github/workflows/deploy.yml", "name : 🪻 Deploy", "name : 🪻 Docs")
    ],

    "Cargo.toml members ↔ .github/workflows/warm.yml path filter": [
        ("Cargo.toml", ', "crate"', ""),
        (".github/workflows/warm.yml", "      - crate/Cargo.toml\n", "")
    ],

    "Cargo.toml members ↔ lock:sync sources": [
        ("Cargo.toml", ', "crate"', ""),
        ("lock:sync", "crate/Cargo.toml", "other/Cargo.toml")
    ],

    "Cargo.toml rust-version ↔ .mise/config.toml rust pin": [
        ("Cargo.toml", "1.99.1", "1.98.1"),
        (".mise/config.toml", "1.99.1", "1.98.1")
    ],

    "PROOF_TARGETS ↔ the rust:proof binaries the workflows name": [
        (".mise/lib/workspace.bash", " settle)", ")"),
        (".github/workflows/ci.yml", "rust:proof settle", "rust:proof other"),
        (
            ".github/workflows/ci.yml",
            "          - task    : rust:proof settle\n",
            "          - task    : rust:proof corpus\n"
            "            name    : 🥃 Proof · Corpus\n"
            "          - task    : rust:proof settle\n"
        )
    ],

    "README.md Python badge ↔ crate/pyproject.toml requires-python": [
        (".github/README.md", "3.10+", "3.11+"),
        ("crate/pyproject.toml", ">=3.10", ">=3.11")
    ],

    "README.md Rust badge ↔ Cargo.toml rust-version": [
        (".github/README.md", "1.99+", "1.98+"),
        ("Cargo.toml", "1.99.1", "1.98.1")
    ],

    "actions/cache/save in .github/workflows/ci.yml ↔ .github/workflows/warm.yml": [
        (".github/workflows/ci.yml", "save@2222", "save@2223"),
        (".github/workflows/warm.yml", "save@2222", "save@2223")
    ],

    "each 🥃 Proof row's name ↔ the rust:proof binaries it runs": [
        (
            ".github/workflows/ci.yml", "name    : 🥃 Proof · Settle",
            "name    : 🥃 Settle"
        ),
        (".github/workflows/ci.yml", "rust:proof corpus", "rust:proof settle")
    ],

    "lock:check sources ↔ lock:sync sources and outputs": [
        ("lock:check", "Cargo.lock", "uv.lock"),
        ("lock:sync", ".mise/config.toml", ".mise/other.toml"),
        ("lock:sync", "Cargo.lock", "uv.lock")
    ],

    "mise ci tasks ↔ site:upload dependencies": [
        (".mise/tasks/repo/ci.toml", '"site:coverage", ', ""),
        ("site:upload", "site:coverage", "site:report")
    ],

    "mise ci tasks ↔ the tasks its workflows run": [
        (".mise/tasks/repo/ci.toml", '"rust:suite"', '"rust:other"'),
        (".github/workflows/ci.yml", "mise run rust:suite", "mise run rust:other")
    ],

    "site/package.json @shikijs/magic-move patch key ↔ its devDependency pin": [
        ("site/package.json", "magic-move@4.6.0", "magic-move@4.5.0"),
        ("site/package.json", 'magic-move": "4.6.0', 'magic-move": "4.5.0')
    ],

    "site/package.json vite override ↔ its devDependency pin": [
        ("site/package.json", '8.3.5"}, "patched', '8.3.4"}, "patched'),
        ("site/package.json", '8.3.5"}, "overrides', '8.3.4"}, "overrides')
    ],

    "site:test sources ↔ site:press sources": [
        ("site:test", '"**/*"', '"lib/**/*"'),
        ("site:press", "site/**/*", "site/lib/**/*")
    ],

    "wasm:pack sources ↔ restore-wasm hashFiles paths": [
        ("wasm:pack", "wasm/**", "wasm/src/**"),
        (".github/actions/restore-wasm/action.yml", "wasm/**", "wasm/src/**")
    ],

    f"actions/checkout in {WHEEL} ↔ .github/workflows/ci.yml": [
        (WHEEL, "checkout@1111", "checkout@1112"),
        (".github/workflows/ci.yml", "checkout@1111", "checkout@1112")
    ],

    f"actions/checkout in {WHEEL} ↔ .github/workflows/warm.yml": [
        (WHEEL, "checkout@1111", "checkout@1112"),
        (".github/workflows/warm.yml", "checkout@1111", "checkout@1112")
    ]
}

PINS = {
    ".github/CONTRIBUTING.md": (
        "| Local sweep | `mise ci` runs what the `🪻 CI` and `🪻 Deploy` workflows "
        "run, short of uploading coverage |\n"
    ),

    ".github/README.md": (
        "[![Rust](rust.svg)![1.99+](https://img.shields.io/badge/1.99+-8a80cb)]\n"
        "[![Python](python.svg)![3.10+](https://img.shields.io/badge/3.10+-8a80cb)]\n"
    ),

    ".github/actions/restore-wasm/action.yml":
        "key : ${{ hashFiles('wasm/**', 'Cargo.toml') }}\n",

    ".github/workflows/ci.yml": (
        "name : 🪻 CI\n"
        "on:\n"
        "  pull_request:\n"
        "jobs:\n"
        "  check:\n"
        "    steps:\n"
        "      - uses : actions/checkout@1111\n"
        "      - uses : &cache-save actions/cache/save@2222\n"
        "      - run  : mise run rust:suite\n"
        "      - run  : mise run gha:brief ci\n"
        "  proof:\n"
        "    name : ${{ matrix.name }}\n"
        "    strategy:\n"
        "      matrix:\n"
        "        include:\n"
        "          - task    : rust:proof corpus\n"
        "            name    : 🥃 Proof · Corpus\n"
        "          - task    : rust:proof settle\n"
        "            name    : 🥃 Proof · Settle\n"
        "    steps:\n"
        '      - run : mise run -c --report-file "$REPORT" ${{ matrix.task }}\n'
    ),

    ".github/workflows/deploy.yml": (
        "name : 🪻 Deploy\n"
        "on:\n"
        "  pull_request:\n"
        "jobs:\n"
        "  check:\n"
        "    steps:\n"
        "      - run : mise run site:upload\n"
    ),

    ".github/workflows/warm.yml": (
        "on:\n"
        "  push:\n"
        "    paths:\n"
        "      - .mise/lib/workspace.bash\n"
        "      - .mise/tasks/rust/probe\n"
        "      - Cargo.toml\n"
        "      - wasm/Cargo.toml\n"
        "      - crate/Cargo.toml\n"
        "jobs:\n"
        "  warm:\n"
        "    steps:\n"
        "      - uses : actions/checkout@1111\n"
        "      - uses : &cache-save actions/cache/save@2222\n"
    ),

    ".mise/config.toml": (
        "[tools]\n"
        '"github:wasm-bindgen/wasm-bindgen" = { version = "0.2.130", os = ["linux"] }\n'
        'maturin = "1.16.0"\n'
        'ruff = "0.17.3"\n'
        'rust = { version = "1.99.1", profile = "minimal" }\n'
    ),

    ".mise/lib/workspace.bash": "PROOF_TARGETS=(corpus settle)\n",

    ".mise/tasks/repo/ci.toml": (
        '["repo:ci"]\n'
        'run = ["mise doctor project", '
        '{ tasks = ["site:coverage", "rust:proof", "rust:suite"] }, '
        '{ task = "rust:wheel" }]\n'
    ),

    "Cargo.lock": (
        '[[package]]\nname = "anyhow"\nversion = "1.0.0"\n\n'
        '[[package]]\nname = "wasm-bindgen"\nversion = "0.2.130"\n'
    ),

    "Cargo.toml": (
        '[workspace]\nmembers = ["wasm", "crate"]\n\n'
        '[workspace.package]\nrust-version = "1.99.1"\n'
    ),

    "crate/Cargo.toml": '[package.metadata.ruff]\nrelease = "0.17.3"\n',

    "crate/pyproject.toml": (
        '[build-system]\nrequires = ["setuptools", "maturin==1.16.0"]\n\n'
        '[project]\nrequires-python = ">=3.10"\n'
    ),

    WHEEL: (
        "steps:\n"
        "  - uses : actions/checkout@1111\n"
        "  - uses : PyO3/maturin-action@3333\n"
        "    with:\n"
        "      maturin-version : v1.16.0\n"
    ),

    "site/package.json": dumps(
        {
            "devDependencies"     : {"@shikijs/magic-move": "4.6.0", "vite": "8.3.5"},
            "overrides"           : {"postcss": "8.5.32", "vite": "8.3.5"},
            "patchedDependencies" : {"@shikijs/magic-move@4.6.0": "magic-move.patch"}
        }
    )
}
HELP = """\
Usage: mise [FLAGS] [TASK] [SUBCOMMAND]

Commands:
  audit         Check tool versions for known vulnerabilities
  backends      Manage backends [aliases: b, backend,
                backend-list]
  run           Run tasks and their dependencies [aliases: r]
  help          Print this message or the help of the given
                subcommand(s)

Arguments:
  [TASK]  Task to run
"""
PRESS = (
    "jobs:\n"
    "  press:\n"
    "    steps:\n"
    "      - name : Restore the highlight cache\n"
    "        uses : actions/cache/restore@1111\n"
    "        with:\n"
    "          key          : highlights-${{ runner.os }}-${{ github.sha }}\n"
    "          path         : .cache/highlight\n"
    "          restore-keys : highlights-${{ runner.os }}-\n"
    "\n"
    "      - name : Save the highlight cache\n"
    "        if   : ${{ github.event_name != 'pull_request' }}\n"
    "        uses : actions/cache/save@1111\n"
    "        with:\n"
    "          key  : highlights-${{ runner.os }}-${{ github.sha }}\n"
    "          path : .cache/highlight\n"
    "\n"
    "      - name : Save the wasm module\n"
    "        if   : ${{ github.event_name != 'pull_request' && always() }}\n"
    "        uses : actions/cache/save@1111\n"
    "        with:\n"
    "          key  : ${{ steps.wasm.outputs.key }}\n"
    "          path : site/public/wasm\n"
    "\n"
    "      - name : Restore the wasm build cache\n"
    "        uses : jdx/mr-boxington-action@1111\n"
    "        with:\n"
    "          path : target\n"
)
REPORT  = "::error::{}.yml {} paths omit sources {} reads: ['wasm/**']\n"
RESTORE = ".github/actions/restore-wasm/action.yml"
STAMP   = {
    "if"  : "${{ steps.entry.outputs.cache-hit == 'true' }}",
    "run" : "find site/public/wasm -type f -exec touch {} +"
}
TASKS = [
    {
        "dir"     : "{root}",
        "name"    : "lock:check",
        "depends" : [],
        "sources" : [
            "Cargo.lock", "{root}/.mise/config.toml", "{root}/Cargo.lock",
            "{root}/crate/Cargo.toml", "{root}/wasm/Cargo.toml"
        ]
    },
    {
        "dir"     : "{root}",
        "name"    : "lock:sync",
        "depends" : [],
        "outputs" : ["Cargo.lock"],
        "sources" : [
            "{root}/.mise/config.toml", "{root}/crate/Cargo.toml",
            "{root}/wasm/Cargo.toml"
        ]
    },
    {
        "dir"     : "{root}",
        "name"    : "rust:build",
        "depends" : [],
        "sources" : []
    },
    {
        "dir"     : "{root}/site",
        "name"    : "site:bake",
        "depends" : [],
        "sources" : ["{root}/Cargo.lock"]
    },
    {
        "dir"     : "{root}/site",
        "name"    : "site:press",
        "depends" : ["rust:build", "site:bake", ["wasm:pack", "--release"]],
        "sources" : ["{root}/site/**/*", "!{root}/site/dist/**/*"]
    },
    {
        "dir"     : "{root}/site",
        "name"    : "site:test",
        "depends" : [],
        "sources" : ["**/*", "!dist/**/*"]
    },
    {
        "dir"     : "{root}",
        "name"    : "site:upload",
        "depends" : ["site:coverage"],
        "sources" : []
    },
    {
        "dir"     : "{root}",
        "name"    : "wasm:pack",
        "depends" : [],
        "sources" : ["{root}/Cargo.toml", "{root}/wasm/**"]
    }
]
TREE = {
    "Cargo.lock"       : "",
    "site/dist/app.js" : "",
    "site/index.md"    : "",
    "site/lib/a.ts"    : "",
    "wasm/lib.rs"      : ""
}
UNSTAMPED = (
    "::error::cache restores leaving task outputs older than the checkout: "
    "['{}: site/public/wasm']\n"
)

SKIPPABLE = (
    "::error file=.github/workflows/ci.yml::the gate job can be skipped, its if "
    f"other than {ALWAYS!r}\n"
)


@fixture
def audit(task: Callable[[str], ModuleType]) -> ModuleType:
    """
    Loads the `repo:audit` script.
    """
    return task("repo/audit")


@fixture
def drifted(
    fp      : FakeProcess,
    workdir : Callable[[dict[str, str]], Path]
) -> Callable[[str, str, str], None]:
    """
    Builds a function making the current directory a tree holding `PINS`,
    with `mise` faked to list `TASKS`, after one edit to a pin.
    """
    def write(home: str, pin: str, stray: str):
        """
        Writes the tree and registers the listing with `pin` replaced by
        `stray` in the file or the task `home` names, failing where `home`
        holds no `pin`.
        """
        homes = PINS | {task["name"]: dumps(task) for task in TASKS}
        assert pin in homes[home]
        homes[home] = homes[home].replace(pin, stray)
        listing     = ",".join(homes.pop(task["name"]) for task in TASKS)
        fp.register(
            ["mise", "tasks", "ls", "--json"],
            stdout = f"[{listing}]".replace("{root}", str(workdir(homes)))
        )

    return write


@fixture
def repository(
    fp      : FakeProcess,
    scratch : Callable[[Path], Path],
    workdir : Callable[[dict[str, str]], Path]
) -> Callable[[dict[str, str], list[dict]], Path]:
    """
    Builds a function making the current directory a git repository tracking
    the files it is given, with `mise` faked to list the tasks it is given
    and every `git` call run as given.
    """
    fp.keep_last_process(True)
    fp.pass_command(["git", fp.any()])

    def write(files: dict[str, str], tasks: list[dict]) -> Path:
        """
        Writes and tracks `files`, registers `tasks` as the listing with
        each `{root}` replaced by the tree, and returns the tree.
        """
        root = scratch(workdir(files))
        fp.register(
            ["mise", "tasks", "ls", "--json"],
            stdout = dumps(tasks).replace("{root}", str(root))
        )
        return root

    return write


@fixture
def tree(
    fp         : FakeProcess,
    repository : Callable[[dict[str, str], list[dict]], Path]
):
    """
    Makes the current directory a git repository tracking `TREE`, with
    `mise` faked to list `TASKS` and one config file declaring a tool, and
    every `git` call run as given.
    """
    root = repository(TREE, TASKS)
    fp.register(
        ["mise", "config", "ls", "--json"],
        stdout = dumps([{"path": f"{root}/.mise/config.toml", "tools": ["uv"]}])
    )


@mark.parametrize(
    ("patterns", "path", "selected"),
    [
        param(["*"], "README.md", True, id="star-matches-a-root-file"),
        param(["*"], "docs/README.md", False, id="star-stops-at-a-slash"),
        param(["*.js"], "appxjs", False, id="dot-reads-literally"),
        param(["*.jsx?"], "page.js", True, id="question-mark-takes-none"),
        param(["*.jsx?"], "page.jsx", True, id="question-mark-takes-one"),
        param(["*.jsx?"], "page.jsxx", False, id="question-mark-takes-no-second"),
        param(["*.jsx?"], "page.jsy", False, id="question-mark-other-character"),
        param(["**"], "all/the/files.md", True, id="doublestar-crosses-slashes"),
        param(["**.js"], "index.js", True, id="doublestar-suffix-root"),
        param(["**.js"], "src/js/app.js", True, id="doublestar-suffix-nested"),
        param(["docs/*"], "docs/file.txt", True, id="directory-star-matches"),
        param(["docs/*"], "docs/mona/octocat.txt", False, id="directory-star-stops"),
        param(["docs/**"], "docs/mona/octocat.txt", True, id="directory-doublestar"),
        param(["docs/**/*.md"], "docs/README.md", True, id="slash-no-directory"),
        param(["docs/**/*.md"], "docs/a/markdown/file.md", True, id="slash-nested"),
        param(["**/docs/**"], "docs/hello.md", True, id="leading-root"),
        param(["**/docs/**"], "space/docs/plan/space.doc", True, id="leading-nested"),
        param(["**/README.md"], "README.md", True, id="named-file-root"),
        param(["**/README.md"], "js/README.md", True, id="named-file-nested"),
        param(["**/*src/**"], "my-src/code/js/app.js", True, id="directory-suffix"),
        param(["**/*-post.md"], "path/their-post.md", True, id="file-suffix"),
        param(["**/migrate-*.sql"], "db/sept/migrate-v1.sql", True, id="file-prefix"),
        param(["v[12].[0-9]+.[0-9]+"], "v1.10.1", True, id="plus-takes-several"),
        param(["v[12].[0-9]+.[0-9]+"], "v2.0.0", True, id="plus-takes-one"),
        param(["v[12].[0-9]+.[0-9]+"], "v1..0", False, id="plus-takes-at-least-one"),
        param(["v[12].[0-9]+.[0-9]+"], "v3.0.0", False, id="brackets-unlisted-digit"),
        param(["[CB]at"], "Bat", True, id="brackets-listed-letter"),
        param(["[CB]at"], "Rat", False, id="brackets-unlisted-letter"),
        param(["[1-2]00"], "200", True, id="brackets-range-end"),
        param(["[1-2]00"], "300", False, id="brackets-outside-a-range"),
        param(["[0-9a-z]"], "5", True, id="brackets-inside-a-digit-range"),
        param(["[0-9a-z]"], "q", True, id="brackets-inside-a-letter-range"),
        param(["[0-9a-z]"], "Q", False, id="brackets-outside-both-ranges"),
        param(["*.md", "!README.md"], "hello.md", True, id="negation-other-file"),
        param(["*.md", "!README.md"], "README.md", False, id="negation-excludes"),
        param(["*.md", "!README.md"], "docs/hello.md", False, id="negation-nested"),
        param(["*.md", "!README.md", "README*"], "README.md", True, id="reincluded"),
        param(["*.md", "!README.md", "README*"], "README.doc", True, id="later-match")
    ]
)
def test_filtered_reads_github_globs(
    audit    : ModuleType,
    path     : str,
    patterns : list[str],
    selected : bool
):
    """
    Pins each wildcard and each path row of GitHub's filter pattern cheat
    sheet, the last pattern to match a path deciding.
    """
    assert audit.filtered(path, patterns) is selected


@mark.parametrize(
    ("omitted", "paths"),
    [
        param(set(), COVERING, id="covered"),
        param({"Cargo.lock"}, ["site/**", "wasm/**"], id="string-dependency-omitted"),
        param({"wasm/**"}, OMITTING, id="list-dependency-omitted"),
        param(
            {"site/**/*"},
            ["Cargo.lock", "site/lib/**", "wasm/**"],
            id = "top-level-file-omitted"
        ),
        param(
            set(),
            ["Cargo.lock", "site/index.md", "site/lib/**", "wasm/**"],
            id = "excluded-file-ignored"
        )
    ]
)
@mark.usefixtures("tree")
def test_unfiltered_reports_each_omitted_source(
    audit   : ModuleType,
    omitted : set[str],
    paths   : list[str]
):
    """
    Pins that a source pattern selecting a tracked file the filter misses is
    reported, for a task and for either form of a dependency, whereas a file
    a `!` source excludes is not.
    """
    assert audit.unfiltered(paths, "site:press") == omitted


@mark.parametrize(
    ("module", "pull_request", "push", "reported"),
    [
        param(COVERING, COVERING, COVERING, "", id="covered"),
        param(
            COVERING,
            OMITTING,
            COVERING,
            "::error::checks.toml deploy paths omit sources site:press reads: "
            "['wasm/**']\n",
            id = "deploy-pull-request"
        ),
        param(
            COVERING,
            COVERING,
            OMITTING,
            REPORT.format("deploy", "push", "site:press"),
            id = "deploy-push"
        ),
        param(
            OMITTING,
            COVERING,
            COVERING,
            REPORT.format("module", "push", "wasm:pack"),
            id = "module-push"
        )
    ]
)
@mark.usefixtures("tree")
def test_triggers_reports_each_trigger_omitting_a_source(
    audit        : ModuleType,
    capsys       : CaptureFixture[str],
    module       : list[str],
    pull_request : list[str],
    push         : list[str],
    reported     : str,
    workdir      : Callable[[dict[str, str]], Path]
):
    """
    Pins that both `deploy.yml` triggers are held to the sources of
    `site:press` and the `module.yml` push trigger to those of `wasm:pack`,
    the audit failing on an annotation naming the trigger and the pattern.
    """
    workdir(
        {
            ".github/workflows/draft.yml"  : dumps(
                {"on": {"push": {"branches": ["main"]}}}
            ),
            ".github/scripts/checks.toml"  : f"deploy = {dumps(pull_request)}\n",
            ".github/workflows/deploy.yml" : dumps({"on": {"push": {"paths": push}}}),
            ".github/workflows/module.yml" : dumps({"on": {"push": {"paths": module}}})
        }
    )

    assert audit.triggers() == bool(reported)
    assert capsys.readouterr().out == reported


@mark.parametrize(
    ("push", "reported"),
    [
        param({"branches": ["main"]}, "", id="main"),
        param(
            {"branches": ["main"], "paths": ["crate/Cargo.toml"]},
            "::error::draft.yml push filters other than branches [main]: "
            "[\"paths: ['crate/Cargo.toml']\"]\n",
            id = "paths"
        ),
        param(
            {"branches": ["release/*"]},
            "::error::draft.yml push filters other than branches [main]: "
            "[\"branches: ['release/*']\"]\n",
            id = "other-branch"
        ),
        param(
            {"branches-ignore": ["dev"]},
            "::error::draft.yml push filters other than branches [main]: "
            "[\"branches-ignore: ['dev']\", 'branches: None']\n",
            id = "no-branch"
        ),
        param(
            None,
            "::error::draft.yml push filters other than branches [main]: "
            "['branches: None']\n",
            id = "no-push"
        )
    ]
)
@mark.usefixtures("tree")
def test_triggers_hold_the_draft_push_to_main(
    audit    : ModuleType,
    capsys   : CaptureFixture[str],
    push     : dict | None,
    reported : str,
    workdir  : Callable[[dict[str, str]], Path]
):
    """
    Pins that the `draft.yml` push trigger fails the audit on any filter but
    `branches: [main]`, a path filter or another branch leaving a push to
    `main` with no draft written, and on a trigger with no push at all.
    """
    workdir(
        {
            ".github/scripts/checks.toml"  : f"deploy = {dumps(COVERING)}\n",
            ".github/workflows/deploy.yml" : dumps(
                {"on": {"push": {"paths": COVERING}}}
            ),
            ".github/workflows/draft.yml"  : dumps(
                {"on": {"workflow_dispatch": None} | ({"push": push} if push else {})}
            ),
            ".github/workflows/module.yml" : dumps(
                {"on": {"push": {"paths": COVERING}}}
            )
        }
    )

    assert audit.triggers() == bool(reported)
    assert capsys.readouterr().out == reported


@mark.parametrize(
    ("paths", "sources", "reported"),
    [
        param(COVERING, LIVE, "", id="covered"),
        param(
            COVERING,
            [*LIVE, "{root}/wasm/build"],
            "::error::task sources selecting no tracked file: "
            "['wasm:pack: wasm/build']\n",
            id = "task-source-retired"
        ),
        param(
            [*COVERING, "wasm/build"],
            LIVE,
            "::error::workflow paths selecting no tracked file: "
            "['module.yml push: wasm/build']\n",
            id = "workflow-path-retired"
        ),
        param(
            [*COVERING, "!wasm/target/**"],
            [*LIVE, "!{root}/wasm/target/**"],
            "",
            id = "exclusions-skipped"
        ),
        param(COVERING, [*LIVE, "{root}/site/public/wasm/*"], "", id="outputs-skipped")
    ]
)
def test_patterns_reports_each_entry_selecting_no_tracked_file(
    audit      : ModuleType,
    capsys     : CaptureFixture[str],
    paths      : list[str],
    reported   : str,
    repository : Callable[[dict[str, str], list[dict]], Path],
    sources    : list[str]
):
    """
    Pins that a task source and a workflow path entry left naming a retired
    file each fail the audit on an annotation naming the entry, whereas a
    `!` entry, which excludes rather than selects, and an entry naming a
    task's `outputs` are not held to a file.
    """
    repository(
        TREE | {
            ".github/workflows/module.yml": dumps({"on": {"push": {"paths": paths}}})
        },
        [{
            "dir"     : "{root}",
            "name"    : "wasm:pack",
            "outputs" : ["{root}/site/public/wasm/*"],
            "sources" : sources,
            "depends" : []
        }]
    )

    assert audit.patterns() == bool(reported)
    assert capsys.readouterr().out == reported


@mark.parametrize("trigger", ["push", ["push"], {"schedule": [{"cron": "0 0 * * *"}]}])
def test_patterns_reads_a_trigger_of_every_form(
    audit      : ModuleType,
    repository : Callable[[dict[str, str], list[dict]], Path],
    trigger    : str | list[str] | dict
):
    """
    Asserts that `patterns` reports nothing for a workflow whose `on` is
    a scalar, a list, or a mapping of a key to a list, none filtering on
    paths.
    """
    repository({".github/workflows/draft.yml": dumps({"on": trigger})}, [])

    assert audit.patterns() == 0


def test_drafts_reads_each_workflow_a_pull_request_workflow_calls(
    audit   : ModuleType,
    capsys  : CaptureFixture[str],
    workdir : Callable[[dict[str, str]], Path]
):
    """
    Pins that a workflow a pull-request workflow calls is held to the draft
    guard, whereas one that neither a pull request nor such a workflow runs
    is not read.
    """
    unguarded = "\njobs:\n  settle:\n    runs-on: x\n"
    workdir(
        {
            ".github/workflows/ci.yml": (
                f"on:\n  pull_request:\n    types: {TYPES}\n\njobs:\n  corpus:\n"
                f"    if: {GUARD}\n    uses: $/.github/workflows/corpus.yml\n"
            ),
            ".github/workflows/corpus.yml" : f"on: workflow_call\n{unguarded}",
            ".github/workflows/warm.yml"   : f"on: push\n{unguarded}"
        }
    )

    assert audit.drafts() == 1
    assert capsys.readouterr().out == (
        "::error file=.github/workflows/corpus.yml,line=4::the settle job runs on a "
        "draft, its if lacking the draft guard\n"
    )


@mark.parametrize(
    ("entries", "depends", "reported"),
    [
        param(
            ["site/**/*", "!@gitignore", "site/public/wasm/*"],
            ["site:bake"],
            "",
            id = "added-back"
        ),
        param(
            ["site/**/*", "!@gitignore", "site/public/**"],
            ["site:bake"],
            "",
            id = "folder-added-back"
        ),
        param(["!@gitignore", "site/**/*"], ["site:bake"], "", id="selected-after"),
        param(["site/**/*"], [], "", id="ignored-files-kept"),
        param(["site/lib/**", "!@gitignore"], [], "", id="output-unselected"),
        param(
            ["site/**/*", "!site/public/wasm/**", "!@gitignore"],
            ["site:bake"],
            "",
            id = "output-excluded"
        ),
        param(
            ["site/**/*", "!@gitignore"],
            ["site:bake", "wasm:pack"],
            "",
            id = "writer-depended-on"
        ),
        param(
            ["site/**/*", "!@gitignore"],
            ["site:bake", "site:serve"],
            "",
            id = "writer-depended-on-through-another"
        ),
        param(
            ["site/**/*", "!@gitignore"],
            ["site:bake"],
            LEFT_OUT,
            id = "never-added-back"
        ),
        param(
            ["site/**/*", "wasm/**", "!@gitignore"],
            ["site:bake"],
            LEFT_OUT,
            id = "sources-selected"
        ),
        param(
            ["site/public/wasm/*.js", "!@gitignore"],
            [],
            LEFT_OUT,
            id = "narrower-entry"
        ),
        param(
            ["site/public/wasm/*", "site/**/*", "!@gitignore"],
            ["site:bake"],
            LEFT_OUT,
            id = "added-before"
        ),
        param(
            ["site/**/*", "!@gitignore", "site/public/wasm/*.js"],
            ["site:bake"],
            LEFT_OUT,
            id = "partly-added-back"
        ),
        param(
            ["site/**/*", "!@gitignore", "site/public/wasm/*", "!@gitignore"],
            ["site:bake"],
            LEFT_OUT,
            id = "left-out-again"
        ),
        param(
            ["site/**/*", "!@gitignore", "site/public/wasm/*"],
            [],
            LEFT_OUT_BAKE,
            id = "writer-not-depended-on"
        )
    ]
)
def test_inputs_reports_each_ignored_output_a_task_leaves_out(
    audit       : ModuleType,
    capsys      : CaptureFixture[str],
    depends     : list[str],
    entries     : list[str],
    monkeypatch : MonkeyPatch,
    reported    : str,
    repository  : Callable[[dict[str, str], list[dict]], Path],
    workdir     : Callable[[dict[str, str]], Path]
):
    """
    Pins that a task whose sources select a git-ignored task output before
    `!@gitignore` fails the audit unless a later entry adds the whole output
    back or the task depends on the task writing it, whereas a tracked
    output and one only the user's own excludes file ignores are never left
    out.
    """
    root = repository(
        TREE | {
            ".gitignore"          : "node_modules/\nsite/public/wasm/\n",
            "excludes/git/ignore" : "site/drawn/\n",
            "site/bun.lock"       : ""
        },
        [
            {
                "dir"     : "{root}",
                "name"    : "lock:sync",
                "depends" : [],
                "outputs" : ["site/bun.lock"],
                "sources" : ["Cargo.lock"]
            },
            {
                "dir"     : "{root}/site",
                "name"    : "site:bake",
                "depends" : [],
                "outputs" : ["node_modules/.bun.lock"],
                "sources" : ["bun.lock"]
            },
            {
                "dir"     : "{root}",
                "name"    : "site:draw",
                "depends" : [],
                "outputs" : ["site/drawn/*"],
                "sources" : ["Cargo.lock"]
            },
            {
                "dir"     : "{root}",
                "name"    : "site:serve",
                "depends" : ["wasm:pack"]
            },
            {
                "dir"     : "{root}/site",
                "name"    : "site:typecheck",
                "depends" : depends,
                "sources" : [
                    each if each == "!@gitignore" else sub("^!?", r"\g<0>{root}/", each)
                    for each in entries
                ]
            },
            {
                "dir"     : "{root}",
                "name"    : "wasm:pack",
                "depends" : [],
                "outputs" : ["site/public/wasm/*"],
                "sources" : ["wasm/**"]
            }
        ]
    )
    monkeypatch.setenv("XDG_CONFIG_HOME", str(root / "excludes"))
    workdir({".gitignore": "node_modules/\nsite/bun.lock\nsite/public/wasm/\n"})

    assert audit.inputs() == bool(reported)
    assert capsys.readouterr().out == reported


def test_inputs_reports_an_output_of_a_task_with_no_source(
    audit      : ModuleType,
    capsys     : CaptureFixture[str],
    repository : Callable[[dict[str, str], list[dict]], Path]
):
    """
    Pins that an output of a task declaring no source counts as left out
    even where the reading task depends on that task, since mise reruns a
    dependent only after a dependency with sources runs.
    """
    repository(
        {".gitignore": "site/public/wasm/\n", "site/index.md": ""},
        [
            {
                "dir"     : "{root}",
                "name"    : "site:typecheck",
                "depends" : ["wasm:pack"],
                "sources" : ["{root}/site/**/*", "!@gitignore"]
            },
            {
                "dir"     : "{root}",
                "name"    : "wasm:pack",
                "depends" : [],
                "outputs" : ["site/public/wasm/*"],
                "sources" : []
            }
        ]
    )

    assert audit.inputs() == 1
    assert capsys.readouterr().out == LEFT_OUT


@mark.parametrize(
    ("entries", "left"),
    [
        param(["site/x.wasm", "!@gitignore"], True, id="narrower"),
        param(["site/**/*.ts", "!@gitignore", "site/x.wasm"], False, id="added-after"),
        param(["!@gitignore", "site/x.wasm", "!@gitignore"], True, id="between"),
        param(["site/**/*.ts", "!site/x.wasm", "!@gitignore"], False, id="excluding")
    ]
)
def test_leaves_out_reads_no_excluding_entry_as_selecting(
    audit   : ModuleType,
    entries : list[str],
    left    : bool
):
    """
    Pins that an entry the `output` glob names counts as selecting part
    of the output only where it is no exclusion and sits ahead of the last
    `!@gitignore`, so neither an excluding entry ahead of `!@gitignore` nor
    an entry after it leaves anything out.
    """
    assert audit.leaves_out(entries, "**/*.wasm") is left


@mark.parametrize(
    ("home", "path", "stamp", "reported"),
    [
        param(RESTORE, "site/public/wasm", [STAMP], "", id="stamped"),
        param(
            RESTORE,
            "site/public/wasm",
            [],
            UNSTAMPED.format(RESTORE),
            id = "stamp-absent"
        ),
        param(
            RESTORE,
            "site/public/wasm",
            [STAMP | {"if": STAMP["if"].replace("==", "!=")}],
            UNSTAMPED.format(RESTORE),
            id = "stamp-on-a-miss"
        ),
        param(
            RESTORE,
            "site/public/wasm",
            [STAMP | {"run": STAMP["run"].replace("wasm", "other")}],
            UNSTAMPED.format(RESTORE),
            id = "stamp-on-another-path"
        ),
        param(RESTORE, ".cache/og", [], "", id="no-task-output"),
        param(
            ".github/workflows/deploy.yml",
            "site/public/wasm",
            [],
            UNSTAMPED.format(".github/workflows/deploy.yml"),
            id = "workflow-job"
        )
    ]
)
def test_stamps_reports_each_restore_leaving_outputs_stale(
    audit      : ModuleType,
    capsys     : CaptureFixture[str],
    home       : str,
    path       : str,
    reported   : str,
    repository : Callable[[dict[str, str], list[dict]], Path],
    stamp      : list[dict[str, str]]
):
    """
    Pins that a cache restore bringing back a task's `outputs` fails the
    audit unless a later step touches the restored path under that restore's
    `cache-hit`, in a composite action and in a workflow job, whereas a
    restore holding no task output needs no stamp.
    """
    steps = [
        {"id": "entry", "uses": "actions/cache/restore@1111", "with": {"path": path}},
        *stamp
    ]
    text = dumps(
        {"runs": {"steps": steps}}
        if home == RESTORE
        else {"jobs": {"press": {"steps": steps}}, "on": {"push": {}}}
    )
    repository(
        {home: text},
        [
            {
                "dir"     : "{root}",
                "name"    : "wasm:pack",
                "depends" : [],
                "outputs" : ["site/public/wasm/*"],
                "sources" : []
            }
        ]
    )

    assert audit.stamps() == bool(reported)
    assert capsys.readouterr().out == reported


@mark.parametrize(
    ("stray", "fix", "reported"),
    [
        param("", "", "", id="sound"),
        param(
            "'pull_request' }}",
            "'pull_request' && steps.highlights.outputs.cache-hit != 'true' }}",
            "",
            id = "guard-joined"
        ),
        param(
            "        if   : ${{ github.event_name != 'pull_request' }}\n",
            "",
            f"11::the 'Save the highlight cache' step {UNGUARDED}",
            id = "guard-absent"
        ),
        param(
            "'pull_request' }}",
            "'pull_request' || always() }}",
            f"11::the 'Save the highlight cache' step {UNGUARDED}",
            id = "guard-disjoined"
        ),
        param(
            "!= 'pull_request' }}",
            "== 'pull_request' }}",
            f"11::the 'Save the highlight cache' step {UNGUARDED}",
            id = "guard-inverted"
        ),
        param(
            "'pull_request' }}",
            "'pull_request' && always() || true }}",
            f"11::the 'Save the highlight cache' step {UNGUARDED}",
            id = "guard-disjoined-after-conjunct"
        ),
        param(
            "'pull_request' }}",
            "'pull_request' }} || always()",
            f"11::the 'Save the highlight cache' step {UNGUARDED}",
            id = "guard-trailing-text"
        ),
        param(
            "restore-keys : highlights-${{ runner.os }}-",
            "restore-keys : ${{ runner.os }}-",
            "4::the 'Restore the highlight cache' step restores '${{ runner.os }}-', "
            "no prefix of its key 'highlights-${{ runner.os }}-${{ github.sha }}'\n",
            id = "prefix-inside-key"
        ),
        param(
            "actions/cache/restore@1111",
            "actions/cache@1111",
            f"4::the 'Restore the highlight cache' step {UNGUARDED}",
            id = "combined-unguarded"
        ),
        param(
            "restore-keys : highlights-",
            "restore-keys : highlight-",
            "4::the 'Restore the highlight cache' step restores "
            "'highlight-${{ runner.os }}-', no prefix of its key "
            "'highlights-${{ runner.os }}-${{ github.sha }}'\n",
            id = "prefix-drifted"
        ),
        param(
            "restore-keys : highlights-${{ runner.os }}-\n",
            "restore-keys : |\n            highlights-${{ runner.os }}-\n"
            "            highlights-\n            other-\n",
            "4::the 'Restore the highlight cache' step restores 'other-', no prefix of "
            "its key 'highlights-${{ runner.os }}-${{ github.sha }}'\n",
            id = "prefix-among-several"
        ),
        param(
            "path         : .cache/highlight",
            "path         : .cache/highlights",
            f"4::the 'Restore the highlight cache' step caches '.cache/highlights', "
            f"{UNREAD}",
            id = "restore-path-drifted"
        ),
        param(
            "path         : .cache/highlight",
            "path         : .cache/fixture",
            f"4::the 'Restore the highlight cache' step caches '.cache/fixture', "
            f"{UNREAD}",
            id = "test-module-folder"
        ),
        param(
            "path         : .cache/highlight\n",
            "path         : |\n            .cache/highlight\n"
            "            .cache/other\n",
            f"4::the 'Restore the highlight cache' step caches '.cache/other', "
            f"{UNREAD}",
            id = "path-among-several"
        ),
        param(
            "path : site/public/wasm",
            "path : site/public",
            f"18::the 'Save the wasm module' step caches 'site/public', {UNREAD}",
            id = "output-path-drifted"
        ),
        param(
            "      - name : Save the highlight cache\n"
            "        if   : ${{ github.event_name != 'pull_request' }}\n"
            "        uses",
            "      - uses",
            f"11::the 'actions/cache/save@1111' step {UNGUARDED}",
            id = "nameless"
        ),
        param(
            "      - name : Save the highlight cache\n"
            "        if   : ${{ github.event_name != 'pull_request' }}\n"
            "        uses : actions",
            "      - uses : &cache-save actions",
            f"11::the 'actions/cache/save@1111' step {UNGUARDED}",
            id = "nameless-anchored"
        )
    ]
)
def test_caches_reports_each_cache_step_breaking_a_property(
    audit      : ModuleType,
    capsys     : CaptureFixture[str],
    fix        : str,
    reported   : str,
    repository : Callable[[dict[str, str], list[dict]], Path],
    stray      : str
):
    """
    Pins that a `deploy.yml` cache step fails the audit on an annotation at
    the line naming it, or at its `uses` where it has no name, when it saves
    without the `pull_request` guard leading a `||`-free condition, restores
    under a `restore-keys` entry no prefix of its `key`, or caches a path
    that is neither a `cacheDirFrom` folder of the site code nor a task's
    output folder, a `cacheDirFrom` call in a test module counting for
    neither, whereas a step outside the `actions/cache` family is not read.
    `stray` is replaced by `fix` in the workflow.
    """
    assert stray in PRESS
    repository(
        {
            ".github/workflows/deploy.yml"        : PRESS.replace(stray, fix, 1),
            "site/.vitepress/lib/shared/paths.ts" : (
                "export function highlightCacheDir(metaUrl: string): string {\n"
                "  return cacheDirFrom(repoRoot(metaUrl), 'highlight')\n"
                "}\n"
            ),
            "tests/site/shared/paths.test.ts":
                "expect(cacheDirFrom(root, 'fixture')).toBe(fixture)\n"
        },
        [
            {
                "dir"     : "{root}",
                "name"    : "wasm:pack",
                "depends" : [],
                "outputs" : ["site/public/wasm/*"],
                "sources" : []
            }
        ]
    )

    assert audit.caches() == bool(reported)
    assert capsys.readouterr().out == (
        reported and f"::error file=.github/workflows/deploy.yml,line={reported}"
    )


@mark.parametrize(
    ("home", "stray", "fix", "provisioner", "reported"),
    [
        param(DEPLOY, "", "", "site:provision", "", id="sound"),
        param(
            RESTORE,
            "path : site/public/wasm",
            "path : site/public/wasm-module",
            "site:provision",
            f"{RESTORE},line=4::the 'Restore the wasm module' step caches "
            f"'site/public/wasm-module', {UNREAD}",
            id = "composite-path-drifted"
        ),
        param(
            PROVISION,
            ".cache/apt",
            ".cache/debs",
            "site:provision",
            f"{DEBS},line=4::the 'Restore the WebKit system packages' step caches "
            f"'.cache/apt', {UNREAD}",
            id = "provision-folder-drifted"
        ),
        param(
            DEPLOY,
            "",
            "",
            "site:render",
            f"{DEBS},line=4::the 'Restore the WebKit system packages' step caches "
            f"'.cache/apt', {UNREAD}",
            id = "folder-of-another-task"
        )
    ]
)
def test_caches_reads_the_cache_steps_of_each_composite_deploy_calls(
    audit       : ModuleType,
    capsys      : CaptureFixture[str],
    fix         : str,
    home        : str,
    provisioner : str,
    reported    : str,
    repository  : Callable[[dict[str, str], list[dict]], Path],
    stray       : str
):
    """
    Pins that `caches` reads each cache step of a composite `deploy.yml`
    calls by a `./` or `$/` path, reporting a fault once at the step's
    line in the composite however often it is called, and that a folder
    counts as read where a `provision` task's script names it under
    `$MISE_PROJECT_ROOT`, whereas the same folder named by another task
    does not. `stray` is replaced by `fix` in the file at `home`, and
    `provisioner` names the task whose script names `.cache/apt`.
    """
    files = {
        DEBS: (
            "runs:\n"
            "  using: composite\n"
            "  steps:\n"
            "    - name : Restore the WebKit system packages\n"
            "      uses : actions/cache/restore@1111\n"
            "      with:\n"
            "        key  : webkit-debs\n"
            "        path : .cache/apt\n"
        ),
        DEPLOY: (
            "jobs:\n"
            "  check:\n"
            "    steps:\n"
            "      - uses : ./.github/actions/restore-wasm\n"
            "  press:\n"
            "    steps:\n"
            "      - uses : ./.github/actions/restore-wasm\n"
            "      - uses : $/.github/actions/restore-debs\n"
        ),
        PROVISION : 'cache="$MISE_PROJECT_ROOT/.cache/apt"\n',
        RESTORE   : (
            "runs:\n"
            "  using: composite\n"
            "  steps:\n"
            "    - name : Restore the wasm module\n"
            "      uses : actions/cache/restore@1111\n"
            "      with:\n"
            "        key  : wasm-module\n"
            "        path : site/public/wasm\n"
        )
    }
    assert stray in files[home]
    repository(
        files | {home: files[home].replace(stray, fix, 1)},
        [
            {
                "dir"     : "{root}",
                "file"    : f"{{root}}/{PROVISION}",
                "name"    : provisioner,
                "depends" : [],
                "outputs" : [],
                "sources" : []
            },
            {
                "dir"     : "{root}",
                "file"    : "{root}/.mise/tasks/wasm/pack",
                "name"    : "wasm:pack",
                "depends" : [],
                "outputs" : ["site/public/wasm/*"],
                "sources" : []
            }
        ]
    )

    assert audit.caches() == bool(reported)
    assert capsys.readouterr().out == (reported and f"::error file={reported}")


@mark.parametrize(
    "flow",
    [
        param("on:\n  pull_request:\n    paths: ['**']\n", id="event-absent"),
        param("on:\n  push:\n", id="event-bare"),
        param("on:\n  push:\n    branches: [main]\n", id="paths-absent"),
        param("on: push\n", id="event-scalar")
    ]
)
def test_workflow_paths_fails_without_a_filter(
    audit   : ModuleType,
    capsys  : CaptureFixture[str],
    flow    : str,
    workdir : Callable[[dict[str, str]], Path]
):
    """
    Pins that a trigger declaring no `paths` stops the audit on an
    annotation naming the event and the workflow.
    """
    workdir({".github/workflows/deploy.yml": flow})

    with raises(SystemExit, match="1"):
        audit.workflow_paths("push", "deploy")

    assert capsys.readouterr().out == "::error::no push paths filter in deploy.yml\n"


@mark.parametrize(
    ("event", "types", "check", "gate", "reported"),
    [
        param(
            "pull_request",
            TYPES,
            GUARD,
            "${{ always() && !github.event.pull_request.draft }}",
            "",
            id = "guarded"
        ),
        param("push", "[]", "''", "''", "", id="push-only"),
        param(
            "pull_request",
            "[opened, synchronize, reopened]",
            GUARD,
            GUARD,
            "::error file=.github/workflows/ci.yml,line=2::the pull_request trigger "
            "omits the types ['ready_for_review']\n",
            id = "types-short"
        ),
        param(
            "pull_request",
            "''",
            GUARD,
            GUARD,
            "::error file=.github/workflows/ci.yml,line=2::the pull_request trigger "
            f"omits the types {ALL_MISSING}\n",
            id = "types-empty"
        ),
        param(
            "pull_request",
            TYPES,
            "''",
            GUARD,
            "::error file=.github/workflows/ci.yml,line=6::the check job runs on a "
            "draft, its if lacking the draft guard\n",
            id = "job-unguarded"
        ),
        param(
            "pull_request",
            TYPES,
            GUARD,
            "${{ always() || !github.event.pull_request.draft }}",
            "::error file=.github/workflows/ci.yml,line=10::the gate job runs on a "
            "draft, its if lacking the draft guard\n",
            id = "guard-disjoined"
        ),
        param(
            "pull_request",
            TYPES,
            "${{ !github.event.pull_request.draft && always() }}",
            GUARD,
            "::error file=.github/workflows/ci.yml,line=6::the check job runs on a "
            "draft, its if lacking the draft guard\n",
            id = "guard-leading"
        ),
        param(
            "pull_request",
            None,
            GUARD,
            GUARD,
            "::error file=.github/workflows/ci.yml,line=2::the pull_request trigger "
            f"omits the types {ALL_MISSING}\n",
            id = "types-absent"
        ),
        param(
            "pull_request",
            TYPES,
            None,
            GUARD,
            "::error file=.github/workflows/ci.yml,line=6::the check job runs on a "
            "draft, its if lacking the draft guard\n",
            id = "job-ifless"
        ),
        param(
            "pull_request",
            TYPES,
            "${{ always() && github.event.pull_request.draft }}",
            GUARD,
            "::error file=.github/workflows/ci.yml,line=6::the check job runs on a "
            "draft, its if lacking the draft guard\n",
            id = "guard-unnegated"
        ),
        param(
            "pull_request",
            TYPES,
            "${{ always() || x && !github.event.pull_request.draft }}",
            GUARD,
            "::error file=.github/workflows/ci.yml,line=6::the check job runs on a "
            "draft, its if lacking the draft guard\n",
            id = "guard-disjoined-earlier"
        ),
        param(
            "pull_request",
            TYPES,
            "${{ !github.event.pull_request.draft }} || true",
            GUARD,
            "::error file=.github/workflows/ci.yml,line=6::the check job runs on a "
            "draft, its if lacking the draft guard\n",
            id = "guard-trailing-text"
        )
    ]
)
def test_drafts_reports_each_trigger_and_job_running_on_a_draft(
    audit    : ModuleType,
    capsys   : CaptureFixture[str],
    check    : str | None,
    event    : str,
    gate     : str,
    reported : str,
    types    : str | None,
    workdir  : Callable[[dict[str, str]], Path]
):
    """
    Pins that a `pull_request` trigger omitting a ready activity type and
    a job whose `if` does not end on the draft guard each fail the audit on
    an annotation locating the workflow and the job, whereas a guard joined
    by `||` or leading another condition counts as no guard and a workflow
    no pull request triggers is not read. A `None` drops the `types` or the
    `if` line, posing a trigger with no types and a job with no condition.
    """
    types_line = "" if types is None else f"    types: {types}\n"
    check_line = "" if check is None else f"    if: {check}\n"
    workdir(
        {
            ".github/workflows/ci.yml": (
                f"on:\n  {event}:\n{types_line}\njobs:\n"
                f"  check:\n    runs-on: x\n{check_line}\n  gate:\n    if: {gate}\n"
            )
        }
    )

    assert audit.drafts() == bool(reported)
    assert capsys.readouterr().out == reported


@mark.parametrize(
    ("cancel", "line", "reported"),
    [
        param("false", None, "", id="never"),
        param(
            (
                "${{ github.event_name == 'pull_request' && "
                "!github.event.pull_request.draft }}"
            ),
            None,
            "",
            id = "guarded"
        ),
        param(
            "${{ !github.event.pull_request.draft }}",
            None,
            "",
            id = "guard-alone"
        ),
        param(
            "${{ github.event_name == 'pull_request' }}",
            6,
            "the concurrency lets a draft run cancel a run in progress",
            id = "unguarded"
        ),
        param(
            "true",
            6,
            "the concurrency lets a draft run cancel a run in progress",
            id = "always"
        ),
        param(
            (
                "${{ github.event_name == 'pull_request' || "
                "!github.event.pull_request.draft }}"
            ),
            6,
            "the concurrency lets a draft run cancel a run in progress",
            id = "guard-disjoined"
        ),
        param(
            "${{ !github.event.pull_request.draft }} || true",
            6,
            "the concurrency lets a draft run cancel a run in progress",
            id = "guard-trailing-text"
        ),
        param(
            None,
            None,
            "",
            id = "unset"
        )
    ]
)
def test_drafts_reports_a_concurrency_a_draft_run_cancels_through(
    audit    : ModuleType,
    cancel   : str | None,
    capsys   : CaptureFixture[str],
    line     : int | None,
    reported : str,
    workdir  : Callable[[dict[str, str]], Path]
):
    """
    Pins that a `pull_request` workflow whose `cancel-in-progress` is
    neither `false`, absent, nor ending on the draft guard fails the audit
    on an annotation at the line of that key, since a draft run skipping
    every job would still cancel a ready run in progress.
    """
    cancel_line = "" if cancel is None else f"  cancel-in-progress: {cancel}\n"
    workdir(
        {
            ".github/workflows/ci.yml": (
                f"on:\n  pull_request:\n    types: {TYPES}\n\nconcurrency:\n"
                f"{cancel_line}  group: x\n\njobs:\n  check:\n    if: {GUARD}\n"
            )
        }
    )

    assert audit.drafts() == bool(reported)
    assert capsys.readouterr().out == (
        f"::error file=.github/workflows/ci.yml,line={line}::{reported}\n"
        if reported
        else ""
    )


@mark.parametrize(
    "concurrency",
    [param("", id="absent"), param("concurrency: x\n\n", id="scalar")]
)
def test_drafts_passes_a_workflow_without_a_concurrency_mapping(
    audit       : ModuleType,
    capsys      : CaptureFixture[str],
    concurrency : str,
    workdir     : Callable[[dict[str, str]], Path]
):
    """
    Pins that a `pull_request` workflow with no `concurrency` key, or one
    set to a bare group name, cancels no run and so passes the audit.
    """
    workdir(
        {
            ".github/workflows/ci.yml": (
                f"on:\n  pull_request:\n    types: {TYPES}\n\n{concurrency}"
                f"jobs:\n  check:\n    if: {GUARD}\n"
            )
        }
    )

    assert audit.drafts() == 0
    assert capsys.readouterr().out == ""


@mark.parametrize(
    ("trigger", "line", "missing"),
    [
        param("on: [push, pull_request]\n", 1, ALL_MISSING, id="list"),
        param("on: pull_request\n", 1, ALL_MISSING, id="scalar"),
        param(
            "on:\n  pull_request: {types: [opened]}\n",
            2,
            "['ready_for_review', 'reopened', 'synchronize']",
            id = "inline"
        ),
        param(
            "on:\n  pull_request: # ready\n    types: [opened]\n",
            2,
            "['ready_for_review', 'reopened', 'synchronize']",
            id = "commented"
        )
    ]
)
def test_drafts_locates_a_trigger_of_every_form(
    audit   : ModuleType,
    capsys  : CaptureFixture[str],
    line    : int,
    missing : str,
    trigger : str,
    workdir : Callable[[dict[str, str]], Path]
):
    """
    Pins that a `pull_request` trigger written as a list entry, a bare name,
    an inline mapping, or a key under a trailing comment fails the audit
    on an annotation at the line opening the trigger, or at `on` where the
    trigger has no key of its own.
    """
    workdir(
        {".github/workflows/ci.yml": f"{trigger}\njobs:\n  check:\n    if: {GUARD}\n"}
    )

    assert audit.drafts()
    assert capsys.readouterr().out == (
        f"::error file=.github/workflows/ci.yml,line={line}::the pull_request "
        f"trigger omits the types {missing}\n"
    )


def test_parity_annotates_both_sides_of_a_drifted_pair(
    audit   : ModuleType,
    capsys  : CaptureFixture[str],
    drifted : Callable[[str, str, str], None]
):
    """
    Pins that the annotation for a drifted pair holds the value read from
    each side, and that a pin only one pair reads fails that pair alone.
    """
    drifted(".mise/config.toml", "0.17.3", "0.17.2")

    assert audit.parity() == 1
    assert capsys.readouterr().out == (
        "::error::parity mismatch in .mise/config.toml ruff pin ↔ crate/Cargo.toml "
        "ruff release: '0.17.2' vs '0.17.3'\n"
    )


@mark.parametrize(
    ("triggers", "mapped"),
    [
        param("pull_request", {"pull_request": {}}, id="scalar"),
        param(["push", "pull_request"], {"push": {}, "pull_request": {}}, id="list"),
        param(
            {
                "pull_request" : {"types": ["opened"]},
                "push"         : "",
                "schedule"     : [{"cron": "0 0 * * *"}]
            },
            {"pull_request": {"types": ["opened"]}, "push": {}, "schedule": {}},
            id = "mapping"
        )
    ]
)
def test_events_maps_each_trigger_key_to_its_settings(
    audit    : ModuleType,
    mapped   : dict[str, dict],
    triggers : str | list[str] | dict
):
    """
    Pins that `events` reads the trigger keys of a scalar, a list, and a
    mapping, a key carrying no mapping of its own reading as empty.
    """
    assert audit.events({"on": triggers}) == mapped


@mark.parametrize(("run", "failed"), [("repo:audit", 0), ("repo:lint", 1)])
def test_filters_counts_a_matrix_row_running_the_audit(
    audit       : ModuleType,
    failed      : int,
    monkeypatch : MonkeyPatch,
    run         : str,
    workdir     : Callable[[dict[str, str]], Path]
):
    """
    Pins that a workflow whose matrix row runs `repo:audit` through a report
    file selects the files the audit reads, and that a row running another
    task leaves them unselected beside a job of the same workflow that runs
    the audit for other files.
    """
    workdir(
        {
            ".github/scripts/checks.toml" : "check = ['**']\nlint = ['other/**']\n",
            ".github/workflows/ci.yml"    : (
                "on: pull_request\n"
                "jobs:\n  check:\n    strategy:\n      matrix:\n"
                f"        include:\n          - task: {run}\n"
                "    steps:\n"
                '      - run: mise run -c --report-file "$REPORT" ${{ matrix.task }}\n'
                "  lint:\n    steps:\n      - run: mise run repo:audit\n"
            )
        }
    )
    monkeypatch.setattr(audit, "READ", {"read.txt"})
    monkeypatch.setattr(audit, "tracked", lambda *paths: [])

    assert audit.filters() == failed


@mark.parametrize(("run", "failed"), [("repo:audit", 0), ("repo:lint", 1)])
def test_filters_counts_a_called_workflow_running_the_audit(
    audit       : ModuleType,
    failed      : int,
    monkeypatch : MonkeyPatch,
    run         : str,
    workdir     : Callable[[dict[str, str]], Path]
):
    """
    Pins that a workflow a pull-request workflow calls selects the files the
    audit reads where one of its own jobs runs `repo:audit`, and leaves them
    unselected where none does.
    """
    workdir(
        {
            ".github/scripts/checks.toml" : "deploy = ['**']\n",
            ".github/workflows/ci.yml"    : (
                "on: pull_request\n"
                "jobs:\n  deploy:\n    uses: $/.github/workflows/deploy.yml\n"
            ),
            ".github/workflows/deploy.yml": (
                "on: workflow_call\n"
                f"jobs:\n  checks:\n    steps:\n      - run: mise run {run}\n"
            )
        }
    )
    monkeypatch.setattr(audit, "READ", {"read.txt"})

    assert audit.filters() == failed


@mark.parametrize(
    ("gates", "reported"),
    [
        param({"ci": {}}, "", id="waits-on-every-job"),
        param(
            {"ci": {"needs": "check"}},
            "::error file=.github/workflows/ci.yml::the gate job does not wait on "
            "every other job\n",
            id = "job-left-out"
        ),
        param(
            {"ci": {"name": "Brief"}},
            "::error file=.github/workflows/ci.yml::the gate job keeps the name "
            "'Brief' on a draft\n",
            id = "named-on-a-draft"
        ),
        param(
            {"ci": {"name": GATE.replace("Summary", "Brief")}},
            "::error file=.github/workflows/ci.yml::the gate job keeps the name "
            "'Brief' on a draft\n",
            id = "named-again-on-a-draft"
        ),
        param(
            {"ci": {"name": GATE.replace("Brief", "Renamed")}},
            "::error file=.github/workflows/ci.yml::the workflow ends on 'Renamed', "
            "which main.json omits\n"
            "::error::main.json requires checks no pull-request workflow ends on: "
            "['Brief']\n",
            id = "renamed"
        ),
        param(
            {"ci": {}, "lint": {}},
            "::error::more than one pull-request workflow ends on a required check: "
            "['Brief']\n",
            id = "reported-twice"
        ),
        param({"ci": {"if": GUARD}}, SKIPPABLE, id="skipped-after-a-failure"),
        param(
            {"ci": {"if": ALWAYS.replace("&&", "&& github.actor == 'a' &&")}},
            SKIPPABLE,
            id = "skipped-on-a-condition"
        ),
        param(
            {"ci": {"on": "{pull_request: {paths: ['site/**']}}"}},
            FILTERED,
            id = "paths-filtered"
        ),
        param(
            {"ci": {"on": "{pull_request: {paths-ignore: ['**.md']}}"}},
            FILTERED,
            id = "paths-ignored"
        ),
        param(
            {"ci": {"on": "{pull_request: {}, push: {paths: ['site/**']}}"}},
            "",
            id = "push-filtered"
        )
    ]
)
def test_gates_reports_each_way_a_required_check_passes_early(
    audit    : ModuleType,
    capsys   : CaptureFixture[str],
    gates    : dict[str, dict[str, str]],
    reported : str,
    workdir  : Callable[[dict[str, str]], Path]
):
    """
    Pins that the audit fails where the job reporting the required check
    leaves a job out of its `needs`, keeps its name on a draft, takes a
    name the ruleset does not require, shares that name with the last job of
    another pull-request workflow, or can be skipped off a draft, and where
    its workflow filters pull requests on paths.
    """
    ruleset = {
        "rules": [
            {
                "parameters" : {"required_status_checks": [{"context": "Brief"}]},
                "type"       : "required_status_checks"
            }
        ]
    }
    passing = {
        "if"    : ALWAYS,
        "name"  : GATE,
        "needs" : "[check, plan]",
        "on"    : "pull_request"
    }
    workdir(
        {".github/rulesets/main.json": dumps(ruleset)} | {
            f".github/workflows/{workflow}.yml": (
                "on: {on}\njobs:\n  plan: {{}}\n  check: {{}}\n"
                "  gate:\n    name: {name}\n    if: {if}\n    needs: {needs}\n"
            ).format_map(passing | changes)
            for workflow, changes in gates.items()
        }
    )

    assert audit.gates() == bool(reported)
    assert capsys.readouterr().out == reported


@mark.parametrize(
    ("trigger", "triggered"),
    [
        param("pull_request", True, id="scalar"),
        param("[push, pull_request]", True, id="list"),
        param("{push: {}, pull_request: {}}", True, id="mapping"),
        param("pull_request_target", False, id="scalar-target"),
        param("[push, pull_request_target]", False, id="list-target"),
        param("{push: {}, pull_request_target: {}}", False, id="mapping-target")
    ]
)
def test_pull_request_workflows_reads_the_trigger_keys(
    audit     : ModuleType,
    trigger   : str,
    triggered : bool,
    workdir   : Callable[[dict[str, str]], Path]
):
    """
    Pins that a workflow counts as a pull-request workflow only where
    `pull_request` is one of its trigger keys, so `pull_request_target`
    counts in no form.
    """
    workdir({".github/workflows/ci.yml": f"on: {trigger}\n"})

    assert [path.name for path, _ in audit.pull_request_workflows()] == (
        ["ci.yml"] if triggered else []
    )


@mark.parametrize("failing", [None, "parity", "filters"])
def test_main_reaches_every_check(
    audit       : ModuleType,
    failing     : str | None,
    monkeypatch : MonkeyPatch
):
    """
    Pins that a run calls every check the module docstring lists, in its
    order and whether or not an earlier one fails, that those are all the
    checks the module defines, and that any failing check fails the run.
    """
    ran    = []
    checks = {
        name
        for name, each in vars(audit).items()
        if isfunction(each)
        if signature(each) == signature(audit.main)
    } - {"main"}

    def stub(name: str) -> Callable[[], int]:
        """
        Builds a stand-in for the check `name` that records the call and
        fails where `name` is the failing check.
        """
        def check() -> int:
            """
            Records the call, returning 1 where the check fails.
            """
            ran.append(name)
            return int(name == failing)

        return check

    for name in checks:
        monkeypatch.setattr(audit, name, stub(name))

    assert audit.main() == (failing is not None)
    assert ran == findall(r"(?m)^ {4}(\w+)", audit.__doc__)
    assert set(ran) == checks


@mark.parametrize(
    ("label", "home", "pin", "stray"),
    [(label, *side) for label, sides in DRIFTS.items() for side in sides]
)
def test_parity_reports_each_drifted_side_under_its_label(
    audit   : ModuleType,
    capsys  : CaptureFixture[str],
    drifted : Callable[[str, str, str], None],
    home    : str,
    label   : str,
    pin     : str,
    stray   : str
):
    """
    Pins that drifting either side of a pair, written out or generated,
    fails `parity` on an annotation naming that pair's label.
    """
    drifted(home, pin, stray)

    assert audit.parity() == 1
    assert f"::error::parity mismatch in {label}: " in capsys.readouterr().out


@mark.parametrize(
    ("home", "pin", "stray"),
    [
        param("Cargo.toml", "crate", "crate", id="nothing-drifted"),
        param(
            WHEEL,
            "maturin-action@3333",
            "maturin-action@3334",
            id = "action-pinned-once"
        ),
        param(
            "site/package.json",
            '"postcss": "8.5.32"',
            '"postcss": "8.5.31"',
            id = "override-of-a-transitive"
        ),
        param("site/package.json", '"overrides"', '"resolutions"', id="no-overrides"),
        param(
            "site/package.json",
            '"patchedDependencies"',
            '"patches"',
            id = "no-patched-dependencies"
        )
    ]
)
def test_parity_passes_where_no_pair_differs(
    audit   : ModuleType,
    capsys  : CaptureFixture[str],
    drifted : Callable[[str, str, str], None],
    home    : str,
    pin     : str,
    stray   : str
):
    """
    Pins that `parity` reports nothing for a tree whose pairs agree, leaving
    alone an action pinned in one home and an override of a package the
    manifest does not pin.
    """
    drifted(home, pin, stray)

    assert audit.parity() == 0
    assert capsys.readouterr().out == ""


def test_parity_pairs_each_have_a_drift_row(
    audit   : ModuleType,
    drifted : Callable[[str, str, str], None]
):
    """
    Pins that the labels of the pairs `parity` compares over `PINS` are
    exactly the keys of `DRIFTS`, so a pair the audit adds over `PINS` fails
    this case until `DRIFTS` holds a row for it.
    """
    drifted("Cargo.toml", "crate", "crate")

    assert {label for label, _, _ in audit.parity_pairs()} == set(DRIFTS)


def test_patterns_reports_a_retired_path_choosing_a_set_of_checks(
    audit      : ModuleType,
    capsys     : CaptureFixture[str],
    repository : Callable[[dict[str, str], list[dict]], Path]
):
    """
    Pins that a path in `checks.toml` left naming a retired file fails
    the audit on an annotation naming the entry beside the set it chooses,
    whereas a path selecting a tracked file and a `!` entry pass.
    """
    paths = ["site/**", "!wasm/target/**", "wasm/build"]
    repository(
        TREE | {".github/scripts/checks.toml": f"deploy = {dumps(paths)}\n"},
        []
    )

    assert audit.patterns() == 1
    assert capsys.readouterr().out == (
        "::error::checks.toml paths selecting no tracked file: "
        "['deploy: wasm/build']\n"
    )


@mark.parametrize(
    ("pin", "stray", "rows"),
    [
        param(
            "rust:proof corpus",
            "rust:proof corpus settle",
            [
                ("🥃 Proof · Corpus", ["corpus", "settle"]),
                ("🥃 Proof · Settle", ["settle"])
            ],
            id = "several-binaries"
        ),
        param(
            '      - run : mise run -c --report-file "$REPORT" ${{ matrix.task }}\n',
            '      - run : mise run -c --report-file "$REPORT" ${{ matrix.task }}\n'
            "      - run : mise run gha:brief ci\n",
            [("🥃 Proof · Corpus", ["corpus"]), ("🥃 Proof · Settle", ["settle"])],
            id = "step-after"
        )
    ]
)
def test_proof_rows_read_every_binary_a_row_names(
    audit   : ModuleType,
    drifted : Callable[[str, str, str], None],
    pin     : str,
    rows    : list[tuple[str, list[str]]],
    stray   : str
):
    """
    Pins that a row running `rust:proof` over several binaries reads as
    naming each of them, and that a step after the one running it adds no
    binary.
    """
    drifted(".github/workflows/ci.yml", pin, stray)

    assert audit.proof_rows() == rows


@mark.parametrize(
    ("alias", "listed"),
    [
        param("audit", True, id = "command"),
        param("r", True, id = "first-alias"),
        param("backend-list", True, id = "wrapped-alias"),
        param("invariants", False, id = "unlisted")
    ]
)
def test_tasks_fails_on_an_alias_mise_lists_as_a_command(
    alias  : str,
    audit  : ModuleType,
    capsys : CaptureFixture[str],
    fp     : FakeProcess,
    listed : bool
):
    """
    Pins that `tasks` annotates each task alias matching a command or a
    command's own alias in `mise --help`, wrapped across lines or not, and
    passes an alias the help does not list.
    """
    fp.register(["mise", "tasks", "validate", "--json"], stdout=dumps({"issues": []}))
    fp.register(["mise", "--help"], stdout=HELP)
    fp.register(
        ["mise", "tasks", "ls", "--hidden", "--json"],
        stdout = dumps([{"name": "repo:audit", "aliases": [alias]}])
    )

    assert audit.tasks() == listed
    assert capsys.readouterr().out == (
        f"::error::repo:audit: alias '{alias}' matches a command "
        "`mise --help` lists\n" * listed
    )


def test_reserved_fails_on_a_help_listing_no_commands(
    audit  : ModuleType,
    capsys : CaptureFixture[str],
    fp     : FakeProcess
):
    """
    Pins that `reserved` exits nonzero, annotating the failure, where the
    help carries no `Commands` section.
    """
    fp.register(["mise", "--help"], stdout="Usage: mise\n")

    with raises(SystemExit):
        audit.reserved()
    assert capsys.readouterr().out == "::error::mise --help lists no commands\n"


def test_swept_follows_dependencies_transitively(
    audit   : ModuleType,
    drifted : Callable[[str, str, str], None]
):
    """
    Pins that `swept` reaches a task through another task, keeps a name
    `mise tasks` does not list, and leaves the list it reads as it stood.
    """
    drifted("Cargo.toml", "crate", "crate")
    names = ["site:press", "nowhere:listed"]

    assert audit.swept(names) == {
        "nowhere:listed", "rust:build", "site:bake", "site:press", "wasm:pack"
    }
    assert names == ["site:press", "nowhere:listed"]


@mark.parametrize(
    ("home", "pin", "stray", "reported"),
    [
        param(
            ".github/README.md",
            "rust.svg",
            "ruby.svg",
            "no README.md badge line carries 'rust.svg'",
            id = "badge"
        ),
        param(
            WHEEL,
            "maturin-version",
            "maturin-release",
            "no maturin-version pin in build-wheel/action.yml",
            id = "action-input"
        ),
        param(
            ".github/CONTRIBUTING.md",
            "`mise ci` runs what",
            "`mise ci` reaches what",
            "CONTRIBUTING.md states nothing `mise ci` runs",
            id = "sweep-statement"
        ),
        param(
            ".github/CONTRIBUTING.md",
            ", short of uploading coverage",
            "",
            "CONTRIBUTING.md states nothing `mise ci` runs",
            id = "sweep-statement-upload"
        ),
        param(
            "crate/pyproject.toml",
            "maturin==",
            "maturin>=",
            "maturin build requirement is not an exact pin",
            id = "inexact-build-requirement"
        ),
        param(
            "crate/pyproject.toml",
            "maturin==",
            "pdm==",
            "no build-system requirement named 'maturin'",
            id = "absent-build-requirement"
        ),
        param(
            ".mise/lib/workspace.bash",
            "PROOF_TARGETS=",
            "PROOF_BINARIES=",
            ".mise/lib/workspace.bash declares no PROOF_TARGETS",
            id = "proof-targets"
        ),
        param(
            "Cargo.lock",
            '"wasm-bindgen"',
            '"wasm-pack"',
            "no Cargo.lock package named 'wasm-bindgen'",
            id = "lock-package"
        ),
        param(
            ".github/actions/restore-wasm/action.yml",
            "hashFiles",
            "hashGlobs",
            "no hashFiles call in restore-wasm/action.yml",
            id = "hash-call"
        ),
        param(
            "lock:sync",
            '"outputs": ["Cargo.lock"]',
            '"outputs": {"auto": true}',
            "no outputs declaration in the lock:sync task",
            id = "task-key"
        ),
        param(
            "Cargo.toml",
            "1.99.1",
            "stable",
            "cannot parse major.minor from 'stable'",
            id = "unversioned"
        ),
        param(
            "site/package.json",
            "magic-move@",
            "magic-fade@",
            "no site/package.json devDependency named '@shikijs/magic-fade'",
            id = "patch-key"
        )
    ]
)
def test_parity_stops_on_a_side_holding_no_pin(
    audit    : ModuleType,
    capsys   : CaptureFixture[str],
    drifted  : Callable[[str, str, str], None],
    home     : str,
    pin      : str,
    reported : str,
    stray    : str
):
    """
    Pins that a `fail` in a helper of `parity` stops the audit on one
    annotation naming what is missing.
    """
    drifted(home, pin, stray)

    with raises(SystemExit, match="1"):
        audit.parity()

    assert capsys.readouterr().out == f"::error::{reported}\n"


@mark.parametrize(
    ("table", "version"),
    [
        param("devDependencies",      "^8.3.5",      id = "caret"),
        param("devDependencies",      "~8.3.5",      id = "tilde"),
        param("devDependencies",      ">=8.3.5",     id = "comparator"),
        param("devDependencies",      "8.3.x",       id = "wildcard-patch"),
        param("devDependencies",      "8.3",         id = "partial"),
        param("devDependencies",      "latest",      id = "tag"),
        param("devDependencies",      "workspace:*", id = "protocol"),
        param("overrides",            "^8.5.32",     id = "override"),
        param("dependencies",         "^3.5.45",     id = "dependency"),
        param("optionalDependencies", "^2.3.3",      id = "optional-dependency"),
        param("peerDependencies",     "^3.5.45",     id = "peer-dependency"),
        param("resolutions",          "^1.2.19",     id = "resolution")
    ]
)
def test_exact_reports_each_range_by_its_package(
    audit   : ModuleType,
    capsys  : CaptureFixture[str],
    table   : str,
    version : str,
    workdir : Callable[[dict[str, str]], Path]
):
    """
    Pins that `exact` fails on a range written into a dependency table,
    `overrides`, or `resolutions` of `site/package.json`, naming the package
    beside the range.
    """
    package = {
        "dependencies"         : {"vue": "3.5.45"},
        "devDependencies"      : {"vite": "8.3.5"},
        "optionalDependencies" : {"fsevents": "2.3.3"},
        "overrides"            : {"postcss": "8.5.32"},
        "peerDependencies"     : {"vue": "3.5.45"},
        "resolutions"          : {"rolldown": "1.2.19"}
    }
    name                 = next(iter(package[table]))
    package[table][name] = version
    workdir({"site/package.json": dumps(package)})

    assert audit.exact() == 1
    assert capsys.readouterr().out == (
        "::error::site/package.json dependencies written as a range rather than an "
        f"exact version: ['{name}@{version}']\n"
    )


@mark.parametrize(
    "version",
    [
        param("8.3.5",          id = "release"),
        param("7.1.0-beta",     id = "prerelease"),
        param("2.0.0-alpha.21", id = "dotted-prerelease"),
        param("1.0.0+build.7",  id = "build-metadata")
    ]
)
def test_exact_passes_each_exact_version(
    audit   : ModuleType,
    capsys  : CaptureFixture[str],
    version : str,
    workdir : Callable[[dict[str, str]], Path]
):
    """
    Asserts that `exact` reports nothing for a manifest whose every entry is
    one version, prerelease and build metadata included.
    """
    workdir({"site/package.json": dumps({"devDependencies": {"vite": version}})})

    assert audit.exact() == 0
    assert capsys.readouterr().out == ""
