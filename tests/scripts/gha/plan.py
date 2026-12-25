"""
Checks that the subset matrix reads its family names from structured data,
and pins the paths a pull request that renames a file lists as changed and
the sets of checks `gha:plan checks` chooses for the paths one changes.
"""

from collections.abc import Callable
from pathlib         import Path
from pytest          import CaptureFixture, MonkeyPatch, mark, param
from subprocess      import check_output, run
from types           import ModuleType
from yaml            import safe_load

ROOT = Path(__file__).resolve().parents[3]
SETS = {"check", "corpus", "deploy", "release"}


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
        param("pull_request", ["vendor/a/b.md"], {"check", "release"}, id="vendored"),
        param(
            "pull_request",
            ["crate/src/lib.rs"],
            {"check", "corpus", "deploy"},
            id = "crate-source"
        ),
        param("pull_request", ["crate/Cargo.toml"], SETS, id="crate-manifest"),
        param(
            "pull_request",
            ["LICENSE", "vendor/a/b.md"],
            {"check", "deploy", "release"},
            id = "each-path-counts"
        ),
        param("workflow_dispatch", [], {"check"}, id="by-hand")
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
    change, a Markdown file at the root choosing none, and that a run by
    hand takes the `check` rows alone.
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
