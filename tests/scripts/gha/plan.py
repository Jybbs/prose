"""
Checks that the subset matrix reads its family names from structured data,
and pins the sets of checks `gha:plan checks` chooses for the paths a pull
request changes.
"""

from collections.abc import Callable
from pathlib         import Path
from pytest          import CaptureFixture, MonkeyPatch, mark, param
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
