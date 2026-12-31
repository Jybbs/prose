"""
Checks that the subset matrix reads its family names from structured data,
and pins the paths a pull request that renames a file lists as changed, the
sets of checks `gha:plan checks` chooses for the paths one changes, which
pull requests `gha:plan` builds wheels on, and the lines a wheel plan emits.
"""

from collections.abc   import Callable
from pathlib           import Path
from pytest            import CaptureFixture, MonkeyPatch, mark, param
from pytest_subprocess import FakeProcess
from subprocess        import check_output, run
from types             import ModuleType
from yaml              import safe_load

CHECKS = """
check   = ["**"]
release = [".mise/config.toml", ".mise/mise.lock", "Cargo.lock", "vendor/**"]
"""

CONFIG = """
min_version = "1"
[env]
FLAGS = "a"
[settings]
jobs = 1
[tasks.lint]
run = "a"
[tool_config]
locked = true
[tools]
bun          = "1"
maturin      = "1"
mr-boxington = "1"
python       = "1"
rust         = { version = "1", profile = "minimal" }
uv           = "1"
"""

LOCK = """
[[tools.bun]]
version = "1"
[[tools.maturin]]
version = "1"
[[tools.mr-boxington]]
version = "1"
[[tools.python]]
version = "1"
[[tools.rust]]
version = "1"
[[tools.uv]]
version = "1"
"""

PLATFORMS = """
[[platforms]]
label   = "Linux"
name    = "linux"
pattern = "*linux*.whl"
runner  = "ubuntu"
smoke   = true
[[platforms]]
cached  = true
label   = "Windows"
name    = "windows"
pattern = "*win*.whl"
runner  = "windows"
[[platforms]]
label   = "Source"
name    = "sdist"
pattern = "*.tar.gz"
"""

ROOT = Path(__file__).resolve().parents[3]
SETS = {"browser", "check", "corpus", "deploy", "release"}


@mark.parametrize(
    ("changed", "old", "new", "expected"),
    [
        param(["Cargo.lock"], "", "", True, id = "crate lockfile"),
        param(["vendor/patched/src/lib.rs"], "", "", True, id = "vendored source"),
        param(["Cargo.lock", ".mise/config.toml"], "", "", True, id = "beside pins"),
        *(
            param(
                [".mise/config.toml"],
                f'{tool:12} = "1"',
                f'{tool:12} = "2"',
                tool != "bun",
                id = tool
            )
            for tool in ("bun", "maturin", "mr-boxington", "python", "uv")
        ),
        param([".mise/config.toml"], '"minimal"', '"default"', True, id = "profile"),
        param([".mise/config.toml"], 'FLAGS = "a"', 'FLAGS = "b"', True, id = "env"),
        param([".mise/config.toml"], 'min_version = "1"', "", True, id = "floor"),
        param([".mise/config.toml"], "jobs = 1", "jobs = 2", True, id = "setting"),
        param([".mise/config.toml"], "locked = true", "", True, id = "tool_config"),
        param([".mise/config.toml"], 'run = "a"', 'run = "b"', False, id = "task"),
        *(
            param(
                [".mise/mise.lock"],
                f'[[tools.{tool}]]\nversion = "1"',
                f'[[tools.{tool}]]\nversion = "2"',
                tool != "bun",
                id = f"{tool} locked"
            )
            for tool in ("bun", "maturin", "mr-boxington", "python", "rust", "uv")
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
    `release` paths select, and for a change to the mise config or lockfile
    only where it reaches a pin, a setting, or a variable a wheel build
    reads.
    """
    workdir({".github/scripts/checks.toml": CHECKS})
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


@mark.parametrize(("built", "line"), [(False, "wheels=false"), (True, "wheels=true")])
def test_a_wheel_plan_emits_its_matrix_its_smoke_wheel_and_its_verdict(
    built       : bool,
    capsys      : CaptureFixture[str],
    line        : str,
    monkeypatch : MonkeyPatch,
    task        : Callable[[str], ModuleType],
    workdir     : Callable[..., Path]
):
    """
    Pins that the wheel plan emits a row for each platform carrying a
    runner, holding the fields a matrix row reads, then the rows marked
    `cached` alone, the wheel the smoke test installs, and whether the run
    builds any.
    """
    workdir({".github/scripts/platforms.toml": PLATFORMS})
    plan = task("gha/plan")
    monkeypatch.setattr(plan, "alters_wheels", lambda: built)
    for name in ("GITHUB_OUTPUT", "GITHUB_REF_TYPE"):
        monkeypatch.delenv(name, raising=False)

    plan.wheels()

    windows = '{"cached": true, "name": "windows", "runner": "windows"}'
    assert capsys.readouterr().out.splitlines() == [
        f'matrix={{"include": [{{"name": "linux", "runner": "ubuntu"}}, {windows}]}}',
        f'cached={{"include": [{windows}]}}',
        "smoke=wheels-linux", line
    ]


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


@mark.parametrize(
    ("event", "paths", "chosen"),
    [
        param("pull_request", ["NOTES.md"], set(), id="root-markdown"),
        param("pull_request", ["LICENSE"], {"deploy"}, id="license"),
        param("pull_request", ["site/package.json"], {"deploy"}, id="site"),
        param("pull_request", ["site/pages/a.md"], {"check", "deploy"}, id="site-page"),
        param(
            "pull_request",
            ["tests/site/pages/nested/extra.test.ts"],
            {"deploy"},
            id = "site-page-suite"
        ),
        param(
            "pull_request",
            ["tests/site/wasm/smoke.test.ts"],
            {"deploy"},
            id = "site-wasm-suite"
        ),
        param(
            "pull_request",
            ["vendor/a/b.md"],
            {"browser", "check", "release"},
            id = "vendored"
        ),
        param(
            "pull_request",
            [".github/workflows/ci.yml"],
            {"browser", "check"},
            id = "check-alone"
        ),
        param(
            "pull_request",
            [".github/workflows/corpus.yml"],
            {"browser", "check", "corpus"},
            id = "check-with-corpus"
        ),
        param(
            "pull_request",
            ["crate/src/lib.rs"],
            {"check", "corpus", "deploy"},
            id = "crate-source"
        ),
        param(
            "pull_request",
            ["crate/Cargo.toml"],
            SETS - {"browser"},
            id = "crate-manifest"
        ),
        param(
            "pull_request",
            ["LICENSE", "vendor/a/b.md"],
            {"check", "deploy", "release"},
            id = "each-path-counts"
        ),
        param(
            "pull_request",
            [
                ".github/actions/prune-caches/action.yml",
                ".github/scripts/checks.toml",
                ".mise/lib/python.bash",
                ".mise/tasks/gha/brief.py"
            ],
            {"check", "corpus", "deploy"},
            id = "no-wheel-input"
        ),
        param("workflow_dispatch", [], {"browser", "check"}, id="by-hand")
    ]
)
def test_checks_chooses_each_set_a_changed_path_selects(
    capsys      : CaptureFixture[str],
    chosen      : set[str],
    event       : str,
    monkeypatch : MonkeyPatch,
    paths       : list[str],
    task        : Callable[[str], ModuleType]
):
    """
    Pins the sets the repository's own path lists choose for each kind of
    change, a Markdown file at the root choosing none, that a run by hand
    takes the `check` rows, and that `browser` joins `check` wherever the
    change leaves `deploy` out and nowhere else.
    """
    plan = task("gha/plan")
    monkeypatch.chdir(ROOT)
    monkeypatch.delenv("GITHUB_OUTPUT", raising=False)
    monkeypatch.setenv("GITHUB_EVENT_NAME", event)
    monkeypatch.setattr(plan, "changed", lambda: paths)

    plan.checks()

    assert capsys.readouterr().out.splitlines() == [
        f"{job}={'true' if job in chosen else 'false'}" for job in sorted(SETS)
    ]


def test_changed_lists_a_renamed_file_under_both_paths(
    monkeypatch : MonkeyPatch,
    scratch     : Callable[[Path], Path],
    task        : Callable[[str], ModuleType],
    tmp_path    : Path,
    workdir     : Callable[..., Path]
):
    """
    Pins that a file a pull request renames is listed under the path it
    left and the path it took, so moving a source file to a Markdown file
    at the root still selects the checks reading the source, and that a path
    outside ASCII is listed as written, without the quotes Git adds.
    """
    clone    = tmp_path / "clone"
    upstream = scratch(workdir({"crate/src/lib.rs": "fn a() {}\n"}, root="upstream"))
    for root, *command in (
        (upstream, "commit", "-qm", "main"),
        (tmp_path, "clone", "-q", upstream.as_uri(), clone),
        (clone, "mv", "crate/src/lib.rs", "NOTES☂.md"),
        (clone, "commit", "-qm", "move")
    ):
        run(["git", *command], check=True, cwd=root)
    monkeypatch.chdir(clone)
    monkeypatch.setenv("GITHUB_EVENT_NAME", "pull_request")
    monkeypatch.setenv(
        "PARENT",
        check_output(["git", "rev-parse", "HEAD^"], text=True).strip()
    )

    assert task("gha/plan").changed() == ["NOTES☂.md", "crate/src/lib.rs"]


def test_ci_runs_each_set_on_the_output_choosing_it():
    """
    Asserts that `ci.yml` declares one plan output per set of checks and
    that the job of the same name runs only where that output is `true`.
    """
    jobs = safe_load((ROOT / ".github/workflows/ci.yml").read_text())["jobs"]
    assert jobs["plan"]["outputs"] == {
        job: f"${{{{ steps.checks.outputs.{job} }}}}" for job in SETS
    }
    assert {job: jobs[job]["if"] for job in SETS} == {
        job: (
            f"${{{{ needs.plan.outputs.{job} == 'true' && "
            "!github.event.pull_request.draft }}"
        )
        for job in SETS
    }
