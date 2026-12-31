"""
Pins the Deploy and Warm gates `gha:brief` renders, reading the jobs each
judges from the `gate` job's `needs` in `deploy.yml` and `warm.yml`, so
a row the workflow waits on and the verdict leaves out fails here, the
line the Draft summary renders for each outcome `gha:cut` emits, the
workflow token the Deploy site build and the CI gate read GitHub with,
the concurrency group and the secrets of each workflow CI calls, and the
job dependencies and build profile the Deploy, Release, and CI workflows
declare.
"""

from collections.abc   import Callable
from json              import dumps
from pathlib           import Path
from pytest            import CaptureFixture, MonkeyPatch, fixture, mark, param, raises
from pytest_subprocess import FakeProcess
from re                import findall, search
from tomllib           import loads
from types             import ModuleType
from yaml              import BaseLoader, load as load_yaml, safe_load

ROOT   = Path(__file__).resolve().parents[3]
CALLED = {
    job["uses"].removeprefix("$/"): job.get("secrets", {})
    for job in safe_load(
        (ROOT / ".github/workflows/ci.yml").read_text()
    )["jobs"].values()
    if "uses" in job
}
CHOSEN = [*safe_load(
    (ROOT / ".github/workflows/ci.yml").read_text()
)["jobs"]["plan"]["outputs"]]
COMMIT  = "[`abcdef0`](https://example.test/owner/repo/commit/abcdef012345)"
CUT     = safe_load((ROOT / ".github/workflows/draft.yml").read_text())["jobs"]["cut"]
DRAFT   = "https://example.test/owner/repo/releases/tag/untagged-1"
JOBS    = safe_load((ROOT / ".github/workflows/deploy.yml").read_text())["jobs"]
PAGE    = "https://example.test/owner/repo/actions/runs/1/job/2"
RELEASE = safe_load((ROOT / ".github/workflows/release.yml").read_text())["jobs"]
TABLE   = ["", "| Check | Result |", "|---|---|"]
URL     = "https://preview.example.test"
WARM    = safe_load((ROOT / ".github/workflows/warm.yml").read_text())["jobs"]


def load(path: str) -> dict:
    """
    Parses the YAML file at `path` under the repository root.
    """
    return safe_load((ROOT / path).read_text())


@fixture
def gate(
    capsys      : CaptureFixture[str],
    monkeypatch : MonkeyPatch,
    task        : Callable[[str], ModuleType]
) -> Callable[..., tuple[int, str]]:
    """
    Builds a function running the Deploy gate with each job the workflow's
    gate needs passing unless named, the pull request's `preview` skipped
    as on a push to `main`, and returning the exit code and the summary
    it printed.
    """
    monkeypatch.chdir(ROOT)
    monkeypatch.delenv("GITHUB_STEP_SUMMARY", raising=False)
    monkeypatch.setenv("GITHUB_REPOSITORY", "owner/repo")
    monkeypatch.setenv("GITHUB_SERVER_URL", "https://example.test")
    monkeypatch.setenv("REF", "main")
    monkeypatch.setenv("SHA", "abcdef012345")
    brief = task("gha/brief")

    def run(**results: str) -> tuple[int, str]:
        """
        Runs the gate over `results`, a job's result by its name.
        """
        needs = {job: {
            "result": results.get(job, "skipped" if job == "preview" else "success")
        } for job in JOBS["gate"]["needs"]}
        for job in ("deploy", "preview"):
            if needs[job]["result"] == "success":
                needs[job]["outputs"] = {"url": URL}
        monkeypatch.setenv("NEEDS", dumps(needs))
        with raises(SystemExit) as stopped:
            brief.Summary().deploy()
        return int(stopped.value.code), capsys.readouterr().out

    return run


@mark.parametrize(
    ("job", "stage"),
    [
        ("browser", "Browser"),
        ("fit", "Squeeze"),
        ("render", "Render"),
        ("sweep", "Axe or Handle")
    ]
)
def test_a_failed_browser_row_names_its_stage(
    gate  : Callable[..., tuple[int, str]],
    job   : str,
    stage : str
):
    """
    Pins that a failed browser row skips the publish and that the summary
    names that row rather than the job it skipped.
    """
    code, summary = gate(**{"deploy": "skipped", job: "failure"})
    assert code == 1
    assert f"{stage} failed" in summary


def test_a_called_deploy_leaves_the_shared_rows_to_the_run_that_covers_them():
    """
    Asserts that each `shared` row of `deploy.yml` repeats a `check` row of
    `ci.yml` and skips where the calling run takes those rows itself, while
    no other row runs in both.
    """
    flow   = load(".github/workflows/ci.yml")["jobs"]
    check  = {row["task"] for row in flow["check"]["strategy"]["matrix"]["include"]}
    listed = {
        job: {row["task"] for row in JOBS[job]["strategy"]["matrix"]["include"]}
        for job in ("checks", "shared")
    }
    assert listed["shared"] <= check
    assert not listed["checks"] & check
    assert JOBS["shared"]["if"] == (
        "${{ !inputs.covered && !github.event.pull_request.draft }}"
    )
    assert flow["deploy"]["with"] == {
        "covered": "${{ needs.plan.outputs.check == 'true' }}"
    }


def test_a_failed_check_beside_a_live_preview_names_its_stage(
    gate: Callable[..., tuple[int, str]]
):
    """
    Asserts that a pull request run whose preview published and whose Render
    row failed exits 1 and names the failed stage.
    """
    code, summary = gate(deploy="skipped", preview="success", render="failure")
    assert code == 1
    assert "Render failed" in summary


def test_a_failed_sweep_names_each_row_it_holds(gate: Callable[..., tuple[int, str]]):
    """
    Asserts that the stage a failed `sweep` job reports joins the name each
    of its rows in `deploy.yml` carries after its emoji, so a row renamed
    there fails here until the summary names it.
    """
    assert search(
        r"\*\*(.+) failed\*\*",
        gate(deploy="skipped", sweep="failure")[1]
    )[1] == " or ".join(
        dict.fromkeys(
            row["name"].split()[1]
            for row in JOBS["sweep"]["strategy"]["matrix"]["include"]
        )
    )


def test_a_preview_alone_passes_the_gate(gate: Callable[..., tuple[int, str]]):
    """
    Asserts that a pull request run, whose `deploy` is skipped and whose
    `preview` published, exits 0 on the preview's URL.
    """
    code, summary = gate(deploy="skipped", preview="success")
    assert code == 0
    assert URL in summary


@mark.parametrize("result", ["cancelled", "failure"])
def test_a_failed_publish_fails_the_gate_beside_a_published_one(
    gate   : Callable[..., tuple[int, str]],
    result : str
):
    """
    Asserts that a publishing job that failed or was cancelled fails the
    gate even where the other publishing job succeeded.
    """
    code, summary = gate(deploy="success", preview=result)
    assert code == 1
    assert summary.count("❌") == 1


@mark.parametrize(
    ("workflow", "job", "field"),
    [
        ("ci", "check", "task"),
        ("deploy", "checks", "task"),
        ("warm", "checks", "command")
    ]
)
def test_a_coverage_row_writes_no_cache_note(workflow: str, job: str, field: str):
    """
    Asserts that the coverage row alone turns off the `mbx` cache note.
    """
    checks = load(f".github/workflows/{workflow}.yml")["jobs"][job]
    steps  = {step["name"]: step for step in checks["steps"]}
    assert [
        row["name"] for row in checks["strategy"]["matrix"]["include"]
        if row[field].endswith(":upload")
    ] == ["☂️ Coverage"]
    assert steps["Provision Cargo"]["with"]["summary"] == (
        f"${{{{ !endsWith(matrix.{field}, ':upload') }}}}"
    )


@mark.parametrize(
    ("workflow", "job", "field"),
    [("ci", "check", "task"), ("warm", "checks", "command")]
)
def test_a_rust_coverage_row_installs_the_integration_test_tools(
    workflow : str,
    job      : str,
    field    : str
):
    """
    Import probes run Python, and formatter tests run Ruff.
    """
    jobs = load(f".github/workflows/{workflow}.yml")["jobs"]
    rows = jobs[job]["strategy"]["matrix"]["include"]
    row  = next(row for row in rows if "rust:upload" in row[field].split())
    assert {"cargo-nextest", "python", "ruff"} <= set(row["tools"].split())


def test_a_published_wheel_keeps_its_optimization_settings():
    """
    Asserts that the `release` profile a published wheel builds under
    keeps fat link-time optimization, its codegen units, and the default
    optimization level of a release build.
    """
    assert loads((ROOT / "Cargo.toml").read_text())["profile"]["release"] == {
        "codegen-units" : 16,
        "lto"           : "fat",
        "package"       : {
            "ruff_python_ast"    : {"codegen-units": 1},
            "ruff_python_parser" : {"codegen-units": 1}
        },
        "panic"         : "abort",
        "strip"         : "symbols"
    }


def test_a_pull_request_wheel_restores_the_cache_its_warm_row_saves():
    """
    Asserts that `warm.yml` saves an `mbx` cache under the profile
    a pull request builds for the Windows platforms alone, the ones
    `platforms.toml` marks `cached`, that `release.yml` restores it on a
    pull request for a `cached` row alone and never saves, so a published
    wheel and every other platform restore no object, and that `build-wheel`
    hands both settings on under a key no other row falls back from.
    """
    platforms = loads(
        (ROOT / ".github/scripts/platforms.toml").read_text()
    )["platforms"]
    assert [p["name"] for p in platforms if p.get("cached")] == [
        p["name"] for p in platforms if p.get("runner", "").startswith("windows")
    ]
    assert WARM["plan"]["outputs"] == {"cached": "${{ steps.matrix.outputs.cached }}"}
    assert WARM["wheels"]["strategy"]["matrix"] == (
        "${{ fromJSON(needs.plan.outputs.cached) }}"
    )
    named = {
        job: next(s for s in steps if s["name"] == "Build wheel")["with"]
        for job, steps in {
            "pull" : RELEASE["build"]["steps"],
            "warm" : WARM["wheels"]["steps"]
        }.items()
    }
    build = load(".github/actions/build-wheel/action.yml")
    cargo = next(s for s in build["runs"]["steps"] if s["name"] == "Provision Cargo")
    assert build["inputs"]["save"]["default"] == "false"
    assert build["inputs"]["shared-key"]["default"] == ""
    assert cargo["with"] == {
        "exclusive"  : "true",
        "save"       : "${{ inputs.save }}",
        "shared-key" : "${{ inputs.shared-key }}",
        "tools"      : "rust mr-boxington"
    }
    assert named["warm"]["profile"] == "wheel"
    assert named["warm"]["save"] == "true"
    assert named["warm"]["shared-key"] == "prose-wheel-${{ matrix.name }}"
    assert "save" not in named["pull"]
    assert named["pull"]["shared-key"] == (
        "${{ github.event_name == 'pull_request' && matrix.cached && "
        "format('prose-wheel-{0}', matrix.name) || '' }}"
    )


def test_a_run_with_no_publish_fails_the_gate(gate: Callable[..., tuple[int, str]]):
    """
    Asserts that a run where neither publishing job succeeded fails at the
    Publish stage.
    """
    code, summary = gate(deploy="skipped", preview="skipped")
    assert code == 1
    assert "Publish failed" in summary


def test_a_tools_row_installs_uv_for_its_summary():
    """
    Asserts that `provision-cargo` installs the tools a row names and that
    every `check` row of `ci.yml` and every `checks` and `shared` row of
    `deploy.yml` names uv, which runs `gha:brief` in the summary step of
    each row but the coverage one.
    """
    steps   = load(".github/actions/provision-cargo/action.yml")["runs"]["steps"]
    install = next(step for step in steps if step["name"] == "Install mise tools")
    assert install["with"]["install_args"] == "${{ inputs.tools }}"
    for workflow, job in (("ci", "check"), ("deploy", "checks"), ("deploy", "shared")):
        matrix = load(
            path = f".github/workflows/{workflow}.yml"
        )["jobs"][job]["strategy"]["matrix"]
        for row in matrix["include"]:
            tools = set(row["tools"].split())
            assert "uv" in tools
            if row["task"] in {"repo:audit", "site:lint"}:
                assert "ripgrep" in tools
            if row["task"].startswith("rust:proof"):
                assert "cargo-nextest" in tools


def test_a_wheel_build_passes_its_profile_and_the_wheel_profile_skips_lto():
    """
    Asserts that `build-wheel` hands maturin the profile it was given,
    and that the `wheel` profile turns link-time optimization off, lowers
    the optimization level, and raises the codegen units of the crates the
    `release` profile holds to one.
    """
    steps = load(".github/actions/build-wheel/action.yml")["runs"]["steps"]
    args  = next(s for s in steps if s["name"] == "Run maturin")["with"]["args"]
    assert "format('--profile {0} --locked {1}', inputs.profile, inputs.args)" in args
    assert loads((ROOT / "Cargo.toml").read_text())["profile"]["wheel"] == {
        "codegen-units" : 256,
        "inherits"      : "release",
        "lto"           : "off",
        "opt-level"     : 1,
        "package"       : {
            "ruff_python_ast"    : {"codegen-units": 256},
            "ruff_python_parser" : {"codegen-units": 256}
        }
    }


def test_a_wheel_ships_the_release_profile_on_a_tag_alone():
    """
    Asserts that the wheel build takes the `release` profile on a tag and
    the `wheel` profile, which skips fat link-time optimization, elsewhere.
    """
    step = next(s for s in RELEASE["build"]["steps"] if "profile" in s.get("with", {}))
    assert step["with"]["profile"] == (
        "${{ github.ref_type == 'tag' && 'release' || 'wheel' }}"
    )


def test_brief_declares_no_pyyaml_dependency():
    """
    Asserts that `gha:brief` keeps `pyyaml` out of its PEP 723 metadata,
    since PyPI ships no Python 3.15 wheel for it.
    """
    script = (ROOT / ".mise/tasks/gha/brief.py").read_text(encoding="utf-8")
    assert "pyyaml" not in script.lower()


def test_ci_reuses_the_covered_suite():
    """
    The upload owns the locked suite. A separate suite row would repeat it.
    """
    jobs  = load(".github/workflows/ci.yml")["jobs"]
    tasks = [row["task"] for row in jobs["check"]["strategy"]["matrix"]["include"]]
    assert tasks.count("rust:upload") == 1
    assert "rust:suite" not in tasks
    assert {"rust:proof corpus", "rust:proof settle"} <= set(tasks)


def test_corpus_bake_and_delta_use_probe():
    """
    Asserts that `corpus.yml` passes `PROSE_DELTA_PROFILE=probe` into its
    `bake` and `delta` steps so they reuse the `prose-probe-workspace`
    cache.
    """
    corpus = load(".github/workflows/corpus.yml")["jobs"]
    bake   = {step["name"]: step for step in corpus["bake"]["steps"]}
    delta  = {step["name"]: step for step in corpus["delta"]["steps"]}
    assert bake["Bake the baseline stage and the mutation set"]["env"][
        "PROSE_DELTA_PROFILE"
    ] == "probe"
    assert delta["Serve or rebake the baseline"]["env"][
        "PROSE_DELTA_PROFILE"
    ] == "probe"
    assert delta["Format the head at every width against the baseline"]["env"][
        "PROSE_DELTA_PROFILE"
    ] == "probe"


def test_corpus_jobs_matches_pyyaml_on_the_corpus_workflow(
    task: Callable[[str], ModuleType]
):
    """
    Pins that the standard-library parser in `gha:brief` reads the exact
    same job names and `gate.needs` list from `corpus.yml` as `pyyaml`.
    """
    workflow      = (ROOT / ".github/workflows/corpus.yml").read_text(encoding="utf-8")
    parsed        = safe_load(workflow)["jobs"]
    names, needed = task("gha/brief").corpus_jobs(workflow)

    assert needed == parsed["gate"]["needs"]
    assert {job: names[job] for job in needed} == {
        job: parsed[job]["name"] for job in needed
    }


def test_corpus_jobs_reads_block_needs_and_quoted_names(
    task: Callable[[str], ModuleType]
):
    """
    Pins that `corpus_jobs` handles block-style `needs` lists, quoted job
    names, YAML anchors, and trailing comments.
    """
    sample = (
        "jobs:\n"
        "  alpha:\n"
        "    name : &a 'Alpha Job'\n"
        "  beta:\n"
        '    name : "Beta Job"\n'
        "  gamma:\n"
        "    name : Gamma # note\n"
        "  gate:\n"
        "    name : Brief\n"
        "    needs:\n"
        "      - alpha\n"
        "      - 'beta'\n"
        "      - gamma\n"
    )
    names, needed = task("gha/brief").corpus_jobs(sample)

    assert names == {
        "alpha" : "Alpha Job",
        "beta"  : "Beta Job",
        "gamma" : "Gamma",
        "gate"  : "Brief"
    }
    assert needed == ["alpha", "beta", "gamma"]


@mark.parametrize("job", ["browser", "fit", "render", "sweep"])
def test_a_failed_browser_row_withholds_the_publish(job: str):
    """
    Asserts that the publish job waits on each browser row, so a failure in
    one publishes nothing.
    """
    assert job in JOBS["deploy"]["needs"]


@mark.parametrize("job", JOBS["gate"]["needs"])
def test_a_failed_job_fails_the_gate(gate: Callable[..., tuple[int, str]], job: str):
    """
    Asserts that each job the gate waits on fails it alone.
    """
    assert gate(**{job: "failure"})[0] == 1


def test_every_job_passing_passes_the_gate(gate: Callable[..., tuple[int, str]]):
    """
    Asserts that a run whose every row passed exits 0 on the live preview.
    """
    code, summary = gate()
    assert code == 0
    assert URL in summary


def test_every_job_succeeding_passes_the_warm_gate(
    gate        : Callable[..., tuple[int, str]],
    monkeypatch : MonkeyPatch,
    task        : Callable[[str], ModuleType]
):
    """
    Asserts that the Warm gate passes once every job its `needs` in
    `warm.yml` names succeeded, so it reads no job beyond those.
    """
    needs = {need: {"result": "success"} for need in WARM["gate"]["needs"]}
    monkeypatch.setenv("NEEDS", dumps(needs))
    with raises(SystemExit) as stopped:
        task("gha/brief").Summary().warm()
    assert stopped.value.code == 0


def test_mbx_action_matches_the_local_pin():
    """
    The cache action and the Rust wrapper use the same mbx release.
    """
    tools = loads((ROOT / ".mise/config.toml").read_text())["tools"]
    steps = load(".github/actions/provision-cargo/action.yml")["runs"]["steps"]
    cache = next(
        step for step in steps if "mr-boxington-action" in step.get("uses", "")
    )
    assert cache["with"]["version"] == tools["mr-boxington"]["version"]


def test_no_ci_row_runs_the_debug_build():
    """
    Asserts that no `ci.yml` row runs `rust:build`, whose targets the suite,
    proof, and coverage rows already compile.
    """
    matrix = load(".github/workflows/ci.yml")["jobs"]["check"]["strategy"]["matrix"]
    assert "rust:build" not in {row["task"] for row in matrix["include"]}


def test_provision_cargo_isolates_warm_and_readonly_keys():
    """
    Asserts that `provision-cargo` isolates `save == 'false'` cache keys
    from the `warm-` keys `restore-keys` searches, uses `target` mode,
    writes the `mbx` cache note unless a caller sets `summary` to `false`,
    and keeps an `exclusive` row off every other row's entry and out of the
    mise archives.
    """
    action = load(".github/actions/provision-cargo/action.yml")
    steps  = {step["name"]: step for step in action["runs"]["steps"]}
    mbx    = steps["Restore the mbx cache"]
    assert action["inputs"]["summary"]["default"] is True
    assert mbx["env"] == {
        "NODE_OPTIONS": "${{ inputs.summary == 'false' && "
                        "'--import=data:text/javascript,"
                        "delete%20process.env.GITHUB_STEP_SUMMARY' || '' }}"
    }
    assert mbx["with"]["backend"] == (
        "${{ inputs.shared-key == '' && 'local' || 'github' }}"
    )
    assert mbx["with"]["empty-volume-fallback"] == "false"
    assert mbx["with"]["github-cache-mode"] == "target"
    assert "'ro-' || 'warm-'" in mbx["with"]["cache-key"]
    assert mbx["with"]["restore-keys"].splitlines() == [
        "mbx-${{ runner.os }}-warm-${{ inputs.shared-key }}-",
        "${{ inputs.exclusive != 'true' && "
        "format('mbx-{0}-warm-', runner.os) || '' }}"
    ]
    assert steps["Install mise tools"]["with"]["cache_save"] == (
        "${{ inputs.shared-key != '' && inputs.save != 'false' && "
        "inputs.exclusive != 'true' }}"
    )


def test_the_ci_browser_row_smoke_tests_the_module_beside_the_check_rows():
    """
    Asserts that the `browser` job of `ci.yml` carries the name and the
    runner of the `deploy.yml` one, waits on the plan alone, so it starts
    beside the `check` rows, and runs its steps in order, the smoke test
    on the wasm module it restored going through a report the step after it
    lists even once the test failed, and that `gate` waits on it.
    """
    flow   = load(".github/workflows/ci.yml")["jobs"]
    report = "${{ runner.temp }}/tasks.json"
    steps  = {step["name"]: step for step in flow["browser"]["steps"]}
    assert flow["browser"]["name"] == JOBS["browser"]["name"]
    assert flow["browser"]["needs"] == "plan"
    assert flow["browser"]["runs-on"] == JOBS["browser"]["runs-on"]
    assert "browser" in flow["gate"]["needs"]
    assert [*steps] == [
        "Check out repository", "Provision Cargo", "Restore the wasm module",
        "mise run wasm:smoke", "List the row's tasks"
    ]
    assert steps["Restore the wasm module"] == {
        "id"   : "wasm-module",
        "name" : "Restore the wasm module",
        "uses" : "$/.github/actions/restore-wasm"
    }
    assert steps["mise run wasm:smoke"] == {
        "env"  : {
            "PROSE_WASM_RESTORED" : "${{ steps.wasm-module.outputs.cache-hit }}",
            "REPORT"              : report
        },
        "name" : "mise run wasm:smoke",
        "run"  : 'mise run -c --report-file "$REPORT" wasm:smoke'
    }
    assert steps["List the row's tasks"] == {
        "env"  : {"REPORT": report, "ROW": flow["browser"]["name"]},
        "if"   : "${{ !cancelled() }}",
        "name" : "List the row's tasks",
        "run"  : "mise run gha:brief tasks"
    }


def test_the_deploy_workflow_returns_the_preview_address():
    """
    Pins that `deploy.yml` returns the address its preview published to the
    workflow calling it, whose summary links it.
    """
    flow = load_yaml((ROOT / ".github/workflows/deploy.yml").read_text(), BaseLoader)
    assert flow["on"]["workflow_call"]["outputs"] == {
        "url": {"value": "${{ jobs.preview.outputs.url }}"}
    }


@mark.parametrize("job", WARM["gate"]["needs"])
def test_a_failed_job_fails_the_warm_gate(
    gate        : Callable[..., tuple[int, str]],
    job         : str,
    monkeypatch : MonkeyPatch,
    task        : Callable[[str], ModuleType]
):
    """
    Asserts that each job the Warm gate waits on fails it alone, reading the
    jobs from the `gate` job's `needs` in `warm.yml`.
    """
    needs = {need: {
        "result": "failure" if need == job else "success"
    } for need in WARM["gate"]["needs"]}
    monkeypatch.setenv("NEEDS", dumps(needs))
    with raises(SystemExit) as stopped:
        task("gha/brief").Summary().warm()
    assert stopped.value.code == 1


@mark.parametrize(
    ("state", "line"),
    [
        param(
            "created",
            f"Created the [*Prose* 1.2.3]({DRAFT}) draft from {COMMIT}.",
            id = "created"
        ),
        param(
            "refreshed",
            f"Refreshed the notes of the [*Prose* 1.2.3]({DRAFT}) draft from {COMMIT}.",
            id = "refreshed"
        ),
        param(
            "published",
            f"[*Prose* 1.2.3]({DRAFT}) is already published. Run `mise bump` to move "
            "`crate/Cargo.toml` to the next version.",
            id = "published"
        ),
        param("", f"No draft for *Prose* 1.2.3 was written from {COMMIT}.", id = "none")
    ]
)
@mark.usefixtures("gate")
def test_the_draft_summary_names_each_outcome(
    capsys      : CaptureFixture[str],
    line        : str,
    monkeypatch : MonkeyPatch,
    state       : str,
    task        : Callable[[str], ModuleType]
):
    """
    Pins the line the Draft summary renders for each state `gha:cut` emits,
    linking the draft or the published release, and for a run that stopped
    before it emitted one.
    """
    monkeypatch.setenv("DRAFT_STATE", state)
    monkeypatch.setenv("DRAFT_URL", DRAFT)
    monkeypatch.setenv("VERSION", "1.2.3")

    task("gha/brief").Summary().draft()

    assert capsys.readouterr().out == f"## 🪻 Prose Draft\n\n{line}\n"


def test_the_draft_summary_runs_after_a_failed_cut():
    """
    Asserts that the Draft summary step runs unless the run was cancelled,
    so a cut that failed still renders its line.
    """
    steps = {step["name"]: step for step in CUT["steps"]}
    assert steps["🗞️ Brief"]["if"] == "${{ !cancelled() }}"


def test_the_preview_runs_on_a_pull_request_and_the_deploy_elsewhere():
    """
    Asserts that the preview publishes on a pull request alone and the
    deploy, which waits on every check, on any other event.
    """
    assert JOBS["preview"]["if"].startswith(
        "${{ github.event_name == 'pull_request' && "
    )
    assert JOBS["deploy"]["if"].startswith("${{ github.event_name != 'pull_request'")


def test_the_preview_waits_on_the_two_builds_alone():
    """
    Asserts that the pull request preview waits only for the pressed bundle
    and the wasm module it publishes.
    """
    assert set(JOBS["preview"]["needs"]) == {"browser", "press"}


def test_the_prune_runs_after_a_failed_check_row():
    """
    Asserts that the `deploy.yml` prune runs unless the run was cancelled,
    so the entries a run saved are pruned even where a check row or the site
    build failed.
    """
    assert JOBS["prune"]["if"].startswith(
        "${{ !cancelled() && github.event_name != 'pull_request' && "
    )


def test_the_prune_waits_on_every_job_that_saves_a_cache():
    """
    Asserts that the `deploy.yml` prune starts once every job saving an
    entry has finished, since each entry supersedes one it deletes.
    """
    savers = {
        job for job, declared in JOBS.items()
        if any(
            s.get("uses", "").startswith("actions/cache/save@")
            for s in declared["steps"]
        )
    }
    assert set(JOBS["prune"]["needs"]) == savers == {"browser", "press"}


@mark.usefixtures("gate")
def test_a_row_summary_lists_every_task_its_report_records(
    capsys      : CaptureFixture[str],
    monkeypatch : MonkeyPatch,
    task        : Callable[[str], ModuleType],
    tmp_path    : Path
):
    """
    Pins that the row summary names each task the `mise run` report holds
    with its arguments, status, and duration, in the report's order, and
    that a task with no duration shows a dash.
    """
    report = tmp_path / "tasks.json"
    report.write_text(
        dumps(
            {
                "tasks": [
                    {
                        "name"        : name,
                        "args"        : args,
                        "status"      : status,
                        "duration_ms" : ms
                    }
                    for name, args, status, ms in [
                        ("rust:build", [], "failed", 1500),
                        ("site:bake", ["--fast"], "passed", 20),
                        ("wasm:pack", [], "not_run", None)
                    ]
                ]
            }
        )
    )
    monkeypatch.setenv("REPORT", str(report))
    monkeypatch.setenv("ROW", "🪃 Browser")

    task("gha/brief").Summary().tasks()

    assert capsys.readouterr().out == (
        "## 🪃 Browser\n\n"
        "| Task | Status | Duration |\n"
        "|---|---|---|\n"
        "| `rust:build` | ❌ failed | 1.5s |\n"
        "| `site:bake --fast` | ✅ passed | 0.0s |\n"
        "| `wasm:pack` | ➖ not run | — |\n"
    )


@mark.usefixtures("gate")
def test_a_row_that_wrote_no_report_renders_no_summary(
    capsys      : CaptureFixture[str],
    monkeypatch : MonkeyPatch,
    task        : Callable[[str], ModuleType],
    tmp_path    : Path
):
    """
    Pins that a row whose run ended before `mise run` wrote its report
    renders nothing, so the summary step never fails a row on its own.
    """
    monkeypatch.setenv("REPORT", str(tmp_path / "missing.json"))
    monkeypatch.setenv("ROW", "🪃 Browser")

    task("gha/brief").Summary().tasks()

    assert capsys.readouterr().out == ""


@mark.parametrize("workflow", ["ci", "deploy"])
def test_every_matrix_row_runs_through_a_report(workflow: str):
    """
    Asserts that each matrix row of `ci.yml` and `deploy.yml` runs its task
    with `-c --report-file`, so sibling tasks all report, and that a step
    after it lists them even once the task failed, except in the coverage
    row.
    """
    flow  = load(f".github/workflows/{workflow}.yml")
    steps = flow["jobs"]["check" if workflow == "ci" else "checks"]["steps"]
    run   = next(step for step in steps if "--report-file" in step.get("run", ""))
    after = steps[steps.index(run) + 1]
    assert run["run"].startswith('mise run -c --report-file "$REPORT" ')
    assert after["run"] == "mise run gha:brief tasks"
    assert after["if"] == "${{ !cancelled() && !endsWith(matrix.task, ':upload') }}"
    assert run["env"]["REPORT"] == "${{ runner.temp }}/tasks.json"
    assert after["env"] == {
        "REPORT" : "${{ runner.temp }}/tasks.json",
        "ROW"    : "${{ matrix.name }}"
    }


def test_the_pull_request_gate_lists_every_page_of_the_runs_jobs(
    fp          : FakeProcess,
    monkeypatch : MonkeyPatch,
    task        : Callable[[str], ModuleType]
):
    """
    Pins the endpoint, the paging, and the fields of the `gh api` call the
    gate lists the run's jobs with, and that each line it prints reads as
    one job, a job still running holding no result.
    """
    jobs = [
        {"name": "🪶 Format", "result": "failure", "url": PAGE},
        {"name": "🗞️ Brief", "result": None, "url": PAGE}
    ]
    monkeypatch.setenv("GITHUB_REPOSITORY", "owner/repo")
    monkeypatch.setenv("GITHUB_RUN_ID", "1")
    fp.register(
        [
            "gh", "api",
            "--jq", ".jobs[] | {name, result: .conclusion, url: .html_url}",
            "--paginate", "repos/owner/repo/actions/runs/1/jobs?per_page=100"
        ],
        stdout = "".join(f"{dumps(job)}\n" for job in jobs)
    )

    assert task("gha/brief").run_jobs() == jobs


def test_the_pull_request_gate_reads_github_with_the_workflow_token():
    """
    Asserts that the last job of `ci.yml` passes the workflow token to the
    step listing the run's jobs, and grants that token the `actions: read`
    the listing needs.
    """
    gate  = load(".github/workflows/ci.yml")["jobs"]["gate"]
    steps = {step["name"]: step for step in gate["steps"]}
    assert gate["permissions"] == {"actions": "read", "contents": "read"}
    assert steps["Summarize and gate"]["env"] == {
        "GH_TOKEN" : "${{ github.token }}",
        "NEEDS"    : "${{ toJSON(needs) }}"
    }


def test_the_settle_row_proves_under_the_probe_profile():
    """
    Asserts that the `ci.yml` run step sets `PROSE_PROOF_PROFILE` to `probe`
    for a row carrying `probe`, and that the settle row carries it.
    """
    job  = load(".github/workflows/ci.yml")["jobs"]["check"]
    run  = next(step for step in job["steps"] if "--report-file" in step.get("run", ""))
    rows = {row["task"]: row for row in job["strategy"]["matrix"]["include"]}
    assert run["env"]["PROSE_PROOF_PROFILE"] == (
        "${{ matrix.probe == 'true' && 'probe' || '' }}"
    )
    assert rows["rust:proof settle"]["probe"] == "true"


@mark.parametrize(
    "workflow",
    [path.stem for path in sorted((ROOT / ".github/workflows").glob("*.yml"))]
)
def test_the_pull_request_run_alone_reports_the_required_check(workflow: str):
    """
    Pins that no job of any workflow but the last of `ci.yml` carries the
    name the `main` ruleset requires, and that `ci.yml` drops it off a pull
    request, so a run started by hand on a branch never reports it.
    """
    required, = (
        check["context"]
        for rule in load(".github/rulesets/main.json")["rules"]
        if rule["type"] == "required_status_checks"
        for check in rule["parameters"]["required_status_checks"]
    )
    names = [
        job["name"]
        for job in load(f".github/workflows/{workflow}.yml")["jobs"].values()
        if required in job.get("name", "")
    ]
    assert names == (
        [
            "${{ github.event_name == 'pull_request' && "
            f"!github.event.pull_request.draft && '{required}' || '🗒️ Summary' }}}}"
        ] if workflow == "ci" else []
    )


@mark.parametrize("action", ["provision-cargo", "provision-uv"])
def test_each_provision_action_checks_the_projects_conditions(action: str):
    """
    Asserts that each provision action runs `mise doctor project` as a step
    off Windows, where the doctor checks hold no shell.
    """
    steps  = load(f".github/actions/{action}/action.yml")["runs"]["steps"]
    doctor = [step for step in steps if step.get("run") == "mise doctor project"]
    assert [step["if"] for step in doctor] == ["${{ runner.os != 'Windows' }}"]


def test_the_site_build_reads_github_with_the_workflow_token():
    """
    Asserts that the Deploy step building the site passes the workflow token
    as `GITHUB_TOKEN`, so its GitHub reads run under the token's rate limit.
    """
    steps = {step["name"]: step for step in JOBS["press"]["steps"]}
    assert steps["Build the site and check internal links"]["env"][
        "GITHUB_TOKEN"
    ] == "${{ github.token }}"


@mark.usefixtures("gate")
def test_the_corpus_summary_renders_every_needed_job_and_passes_skipped_ones(
    capsys      : CaptureFixture[str],
    monkeypatch : MonkeyPatch,
    task        : Callable[[str], ModuleType]
):
    """
    Pins that `Summary().corpus()` renders every job in `corpus.yml`'s
    `gate.needs` in order and exits 0 when every job that ran succeeded.
    """
    needs = {
        job: {"result": "skipped" if job in ("bake", "delta") else "success"}
        for job in load(".github/workflows/corpus.yml")["jobs"]["gate"]["needs"]
    }
    monkeypatch.setenv("NEEDS", dumps(needs))

    with raises(SystemExit) as stopped:
        task("gha/brief").Summary().corpus()

    output = capsys.readouterr().out
    assert stopped.value.code == 0
    assert "| 🥧 Bake | ➖ |" in output
    assert "| 🦋 Delta | ➖ |" in output
    assert "| Subsets | ✅ |" in output


@mark.parametrize(
    ("jobs", "results", "code", "lines"),
    [
        param(
            {
                "🗞️ Brief"              : None,
                "🪓 Unused"             : "neutral",
                "🪶 Format"             : "success",
                "🪻 Corpus / ⚓ Settle" : "skipped"
            },
            {},
            0,
            [],
            id = "passed"
        ),
        param(
            {},
            {"deploy": "success"},
            0,
            ["", f"**Preview** at *[{URL}]({URL})*."],
            id = "previewed"
        ),
        param(
            {"🪻 Corpus / 🦋 Delta": "failure"},
            {"corpus": "failure"},
            0,
            [*TABLE, f"| [🪻 Corpus / 🦋 Delta]({PAGE}) | ➖ failure, reports only |"],
            id = "delta-only"
        ),
        param(
            {"🪻 Corpus / ⚓ Settle": "failure"},
            {"corpus": "failure"},
            1,
            [*TABLE, f"| [🪻 Corpus / ⚓ Settle]({PAGE}) | ❌ failure |"],
            id = "check-failed"
        ),
        param(
            {"🪻 Corpus / ⚓ Settle": "cancelled"},
            {"corpus": "cancelled"},
            1,
            [*TABLE, f"| [🪻 Corpus / ⚓ Settle]({PAGE}) | ❌ cancelled |"],
            id = "check-cancelled"
        ),
        param(
            {},
            {"corpus": "failure"},
            1,
            [*TABLE, "| corpus | ❌ failure |"],
            id = "failure-unlisted"
        ),
        param(
            {"🪻 Corpus / 🦋 Delta": "failure"},
            {"corpus": "failure", "deploy": "failure"},
            1,
            [
                *TABLE,
                f"| [🪻 Corpus / 🦋 Delta]({PAGE}) | ➖ failure, reports only |",
                "| deploy | ❌ failure |"
            ],
            id = "failure-unlisted-beside-delta"
        ),
        param(
            {"🪻 Corpus / 🦋 Delta": "failure"},
            {"corpus": "cancelled"},
            1,
            [
                *TABLE,
                f"| [🪻 Corpus / 🦋 Delta]({PAGE}) | ➖ failure, reports only |",
                "| corpus | ❌ cancelled |"
            ],
            id = "cancelled-beside-delta"
        ),
        param(
            {"🪻 Corpus / 🦋 Delta": "cancelled"},
            {"corpus": "cancelled"},
            1,
            [*TABLE, f"| [🪻 Corpus / 🦋 Delta]({PAGE}) | ❌ cancelled |"],
            id = "delta-cancelled"
        ),
        param(
            {"🪻 Corpus / 🦋 Delta": "cancelled"},
            {"corpus": "failure"},
            1,
            [*TABLE, f"| [🪻 Corpus / 🦋 Delta]({PAGE}) | ❌ cancelled |"],
            id = "delta-cancelled-in-a-failed-corpus"
        ),
        param(
            {"🪶 Format": "failure"},
            {"check": "failure", "corpus": "cancelled", "deploy": "failure"},
            1,
            [
                *TABLE,
                f"| [🪶 Format]({PAGE}) | ❌ failure |",
                "| corpus | ❌ cancelled |", "| deploy | ❌ failure |"
            ],
            id = "sets-unlisted-beside-a-failed-row"
        ),
        param(
            {},
            {"corpus": "cancelled"},
            1,
            [*TABLE, "| corpus | ❌ cancelled |"],
            id = "cancelled"
        ),
        param(
            {},
            {"corpus": "skipped"},
            1,
            [*TABLE, "| corpus | ❌ skipped |"],
            id = "chosen-but-skipped"
        ),
        param(
            {"🪃 Browser": "failure"},
            {"browser": "failure"},
            1,
            [*TABLE, f"| [🪃 Browser]({PAGE}) | ❌ failure |"],
            id = "browser-failed"
        ),
        param(
            {},
            {"browser": "failure"},
            1,
            [*TABLE, "| browser | ❌ failure |"],
            id = "browser-failed-unlisted"
        ),
        param(
            {"🗺️ Plan": "failure"},
            {"plan": "failure"},
            1,
            [*TABLE, f"| [🗺️ Plan]({PAGE}) | ❌ failure |"],
            id = "choice-failed"
        ),
        param(
            {},
            {"plan": "failure"},
            1,
            [*TABLE, "| plan | ❌ failure |"],
            id = "choice-failed-unlisted"
        ),
        param(
            {},
            {"plan": "skipped"},
            1,
            [*TABLE, "| plan | ❌ skipped |"],
            id = "choice-skipped"
        )
    ]
)
@mark.usefixtures("gate")
def test_the_pull_request_gate_reads_every_job_of_the_run(
    capsys      : CaptureFixture[str],
    code        : int,
    jobs        : dict[str, str | None],
    lines       : list[str],
    monkeypatch : MonkeyPatch,
    results     : dict[str, str],
    task        : Callable[[str], ModuleType]
):
    """
    Pins that the one gate fails on a failed or cancelled job, a failure
    it cannot name, a cancelled or chosen set that never ran, or a failed
    or skipped choice, that a failed delta alone decides nothing where a
    cancelled one fails, and that a job still running, neutral, or skipped
    and a set the paths leave out pass. Pins as well that its summary links
    each failed job, names once each set no listed job accounts for, and
    links the preview where one published.
    """
    passed = {
        "check"  : "success",
        "corpus" : "success",
        "deploy" : "skipped",
        "plan"   : "success"
    }
    needs = {job: {"result": result} for job, result in (passed | results).items()}
    needs["plan"]["outputs"] = {"check": "true", "corpus": "true", "deploy": "false"}
    if needs["deploy"]["result"] == "success":
        needs["deploy"]["outputs"] = {"url": URL}
    monkeypatch.setenv("NEEDS", dumps(needs))
    brief = task("gha/brief")
    monkeypatch.setattr(
        brief,
        "run_jobs",
        lambda: [
            {"name": name, "result": result, "url": PAGE}
            for name, result in jobs.items()
        ]
    )

    with raises(SystemExit) as stopped:
        brief.Summary().ci()

    assert stopped.value.code == code
    assert capsys.readouterr().out.splitlines() == [
        "## 🪻 Prose CI", "",
        f"{'❌' if code else '✅'} Run {COMMIT} on `main`. [Coverage]"
        "(https://app.codecov.io/gh/owner/repo/commit/abcdef012345) on **Codecov**.",
        *lines
    ]


@mark.parametrize("output", ["", "false", "true", None])
@mark.parametrize("sets", [*([job] for job in CHOSEN), CHOSEN], ids="-".join)
@mark.usefixtures("gate")
def test_the_pull_request_gate_passes_a_skipped_set_on_a_false_output_alone(
    capsys      : CaptureFixture[str],
    monkeypatch : MonkeyPatch,
    output      : str | None,
    sets        : list[str],
    task        : Callable[[str], ModuleType]
):
    """
    Pins that a set of checks that never ran passes only where the plan gave
    it `false`, and that one the plan gave `true`, an empty output, or no
    output fails the gate and is named, each set alone and all at once.
    """
    given = {job: output for job in sets if output is not None}
    needs = {job: {"result": "skipped"} for job in CHOSEN} | {
        "plan": {
            "outputs" : {job: "false" for job in CHOSEN if job not in sets} | given,
            "result"  : "success"
        }
    }
    monkeypatch.setenv("NEEDS", dumps(needs))
    brief = task("gha/brief")
    monkeypatch.setattr(brief, "run_jobs", list)

    with raises(SystemExit) as stopped:
        brief.Summary().ci()

    unrun = [] if output == "false" else sets
    assert stopped.value.code == bool(unrun)
    assert findall(r"(?m)^\| (\w+) \| ❌ skipped \|$", capsys.readouterr().out) == unrun


def test_the_site_takes_the_module_the_browser_row_tested():
    """
    Asserts that `press` builds the site without packing the wasm module,
    that `browser` uploads the module once its smoke tests passed, and that
    every job reading the pressed bundle waits on both and downloads the
    module into it.
    """
    browser = {step["name"]: step for step in JOBS["browser"]["steps"]}
    press   = {step["name"]: step for step in JOBS["press"]["steps"]}
    upload  = browser["Upload the wasm module"]
    assert "if" not in upload
    assert upload["with"]["path"] == "site/public/wasm"
    assert browser["Build and test the wasm module"]["run"] == "mise run wasm:pack"
    assert browser["Test the restored wasm module"]["run"] == "mise run wasm:smoke"
    assert press["Build the site and check internal links"]["env"][
        "MISE_TASK_SKIP"
    ] == "wasm:pack"
    readers = {
        job: {s["name"]: s for s in JOBS[job]["steps"]}
        for job in JOBS
        if any(s["name"] == "Download the site bundle" for s in JOBS[job]["steps"])
    }
    assert set(readers) == {"deploy", "fit", "preview", "render", "sweep"}
    for job, steps in readers.items():
        assert {"browser", "press"} <= set(JOBS[job]["needs"])
        assert steps["Download the wasm module"]["with"] == {
            "name" : upload["with"]["name"],
            "path" : "site/.vitepress/dist/wasm"
        }


def test_the_sweep_rows_cover_every_page_project():
    """
    Asserts that the `sweep` rows of `deploy.yml` name each `pages-` project
    of the site's Vitest config once and hand it to `site:sweep`, so no
    suite of either scheme or of the opened states goes unrun.
    """
    sweep    = JOBS["sweep"]
    rows     = sweep["strategy"]["matrix"]["include"]
    audit    = next(s for s in sweep["steps"] if "site:sweep" in s.get("run", ""))
    config   = (ROOT / "site/.vitepress/vitest.config.ts").read_text(encoding="utf-8")
    palette  = ROOT / "site/.vitepress/lib/shared/palette.ts"
    declared = search(r"SCHEMES = \[(.+)\]", palette.read_text(encoding="utf-8"))[1]
    schemes  = findall(r"'(\w+)'", declared)
    assert "name: `pages-${scheme}`" in config
    assert sorted(row["pages"] for row in rows) == sorted(
        [*findall(r"name: 'pages-(\w+)'", config), *schemes]
    )
    assert audit["env"]["PROSE_PAGES"] == "${{ matrix.pages }}"
    assert audit["run"].splitlines()[-1] == "mise run site:sweep"


def test_the_wasm_jobs_restore_the_wasm_cache_and_press_restores_none():
    """
    Asserts that `module.yml` `module` restores and saves `prose-wasm`, that
    `deploy.yml` `browser` restores it on a pull request alone and never
    saves it, that `ci.yml` `browser` restores it and never saves it, and
    that `press`, which compiles no wasm, restores no `mbx` cache.
    """
    named = {
        job: next(s for s in steps if s["name"] == "Provision Cargo")["with"]
        for job, steps in {
            "alone"   : load(".github/workflows/ci.yml")["jobs"]["browser"]["steps"],
            "browser" : JOBS["browser"]["steps"],
            "module"  : load(".github/workflows/module.yml")["jobs"]["module"]["steps"],
            "press"   : JOBS["press"]["steps"]
        }.items()
    }
    tools = (
        "rust mr-boxington aqua:jqlang/jq aqua:WebAssembly/binaryen "
        "github:wasm-bindgen/wasm-bindgen agent-browser bun node"
    )
    assert named == {
        "alone"   : {
            "save"       : "false",
            "shared-key" : "prose-wasm",
            "tools"      : f"uv {tools}"
        },
        "browser" : {
            "save"       : "false",
            "shared-key" :
                "${{ github.event_name == 'pull_request' && 'prose-wasm' || '' }}",
            "tools"      : tools
        },
        "module"  : {"shared-key": "prose-wasm", "tools": tools},
        "press"   : {
            "save"       : "false",
            "shared-key" : "",
            "tools"      : "rust mr-boxington bun node aqua:lycheeverse/lychee"
        }
    }


@mark.parametrize("workflow", CALLED)
def test_a_called_workflow_groups_its_runs_under_its_own_name(workflow: str):
    """
    Pins that the concurrency group of each workflow `ci.yml` calls opens on
    that workflow's own name written out, since `github.workflow` names the
    caller in a called run and would place it in the group its caller holds.
    """
    flow = load(workflow)
    assert flow["concurrency"]["group"] == (
        f"{flow['name']}-${{{{ github.head_ref || github.ref }}}}"
    )


@mark.parametrize(("workflow", "passed"), CALLED.items())
def test_a_called_workflow_is_passed_every_secret_it_reads(
    passed   : dict[str, str],
    workflow : str
):
    """
    Pins that each workflow `ci.yml` calls declares the secrets it reads and
    that `ci.yml` passes it those and no other, since a called run reads a
    secret it was not passed as empty.
    """
    text = (ROOT / workflow).read_text(encoding="utf-8")
    call = load_yaml(text, BaseLoader)["on"]["workflow_call"] or {}
    read = set(findall(r"\bsecrets\.(\w+)", text))
    assert set(call.get("secrets", {})) == read
    assert passed == {name: f"${{{{ secrets.{name} }}}}" for name in read}


@mark.parametrize("workflow", CALLED)
def test_a_called_workflow_leaves_the_summary_to_the_run_calling_it(workflow: str):
    """
    Pins that the last job of each workflow `ci.yml` calls runs off a pull
    request alone, whatever the jobs before it returned, the release one
    adding only that its plan builds a wheel.
    """
    clause = "needs.plan.outputs.wheels != 'false' && "
    assert load(workflow)["jobs"]["gate"]["if"] == (
        "${{ always() && github.event_name != 'pull_request' && "
        f"{clause if workflow.endswith('/release.yml') else ''}"
        "!github.event.pull_request.draft }}"
    )


@mark.parametrize("job", ["build", "gate", "sdist"])
def test_a_release_plan_with_no_wheel_skips_the_builds_and_the_gate(job: str):
    """
    Asserts that the wheel builds, the sdist, and the gate each skip where
    `gha:plan` emits `wheels=false`, which the `plan` job hands on.
    """
    assert "plan" in RELEASE[job]["needs"]
    assert "needs.plan.outputs.wheels != 'false' &&" in RELEASE[job]["if"]
    assert RELEASE["plan"]["outputs"]["wheels"] == "${{ steps.matrix.outputs.wheels }}"


def test_validate_starts_without_the_sdist_and_publish_waits_on_every_artifact():
    """
    Asserts that the smoke test waits on the wheels alone while the publish
    job still waits on every wheel, the sdist, and the smoke test.
    """
    assert "sdist" not in RELEASE["validate"]["needs"]
    assert set(RELEASE["publish"]["needs"]) == {"build", "sdist", "validate"}


def test_warm_installs_the_module_tools_for_the_browser_row():
    """
    Asserts that the warm row running `wasm:smoke` installs every tool the
    `module` job provisions, so its smoke tests find them even on a fresh
    module.
    """
    rows  = WARM["checks"]["strategy"]["matrix"]["include"]
    row   = next(row for row in rows if "wasm:smoke" in row["command"].split())
    steps = load(".github/workflows/module.yml")["jobs"]["module"]["steps"]
    step  = next(step for step in steps if step["name"] == "Provision Cargo")
    assert set(step["with"]["tools"].split()) <= set(row["tools"].split())


def test_warm_saves_the_debug_build_under_the_key_the_check_rows_restore():
    """
    Asserts that the warm row running `rust:build` saves its target cache
    under the `shared-key` the `check` rows of `ci.yml` running a debug
    build restore, and that the warm step hands both of the row's cache
    settings on.
    """
    rows   = WARM["checks"]["strategy"]["matrix"]["include"]
    row    = next(row for row in rows if "rust:build" in row["command"].split())
    matrix = load(".github/workflows/ci.yml")["jobs"]["check"]["strategy"]["matrix"]
    keys   = {
        check["shared-key"] for check in matrix["include"]
        if check["task"] in {"py:lint", "rust:parity"}
    }
    warm = next(
        s for s in WARM["checks"]["steps"] if s["name"] == "Provision Cargo"
    )["with"]
    assert keys == {row["shared-key"]} != {""}
    assert row.get("save") != "false"
    assert warm["save"] == "${{ matrix.save }}"
    assert warm["shared-key"] == "${{ matrix.shared-key }}"
