"""
Pins the Deploy and Warm gates `gha:brief` renders, reading the jobs each
judges from the `gate` job's `needs` in `deploy.yml` and `warm.yml`, so a
row the workflow waits on and the verdict leaves out fails here, the line
the Draft summary renders for each outcome `gha:cut` emits, the workflow
token the Deploy site build reads GitHub with, and the job dependencies and
build profile the Deploy, Release, and CI workflows declare.
"""

from collections.abc import Callable
from json            import dumps
from pathlib         import Path
from pytest          import CaptureFixture, MonkeyPatch, fixture, mark, param, raises
from tomllib         import loads
from types           import ModuleType
from yaml            import BaseLoader, load as load_yaml, safe_load

ROOT    = Path(__file__).resolve().parents[3]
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
    [("fit", "Squeeze"), ("render", "Render"), ("sweep", "Axe")]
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


def test_a_preview_alone_passes_the_gate(gate: Callable[..., tuple[int, str]]):
    """
    Asserts that a pull request run, whose `deploy` is skipped and whose
    `preview` published, exits 0 on the preview's URL.
    """
    code, summary = gate(deploy="skipped", preview="success")
    assert code == 0
    assert URL in summary


def test_a_run_with_no_publish_fails_the_gate(gate: Callable[..., tuple[int, str]]):
    """
    Asserts that a run where neither publishing job succeeded fails at the
    Publish stage.
    """
    code, summary = gate(deploy="skipped", preview="skipped")
    assert code == 1
    assert "Publish failed" in summary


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


def test_a_tools_row_installs_uv_for_its_summary():
    """
    Asserts that `provision-cargo` installs uv beside the tools a row names,
    since the row's summary step runs `gha:brief` through `uv run --script`.
    """
    steps   = load(".github/actions/provision-cargo/action.yml")["runs"]["steps"]
    install = next(step for step in steps if step["name"] == "Install mise tools")
    assert install["with"]["install_args"] == "${{ inputs.tools }}"
    for workflow, job in (("ci", "check"), ("deploy", "checks")):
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
    Asserts that `build-wheel` hands maturin the profile it was given, and
    that the `wheel` profile turns link-time optimization off.
    """
    steps = load(".github/actions/build-wheel/action.yml")["runs"]["steps"]
    args  = next(s for s in steps if s["name"] == "Run maturin")["with"]["args"]
    assert "format('--profile {0} --locked {1}', inputs.profile, inputs.args)" in args
    assert loads((ROOT / "Cargo.toml").read_text())["profile"]["wheel"]["lto"] is False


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


@mark.parametrize("job", ["fit", "render", "sweep"])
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


def test_press_and_module_restore_mbx_caches():
    """
    Asserts that `deploy.yml` `press` restores `prose-debug` without saving
    and `module.yml` `module` restores and saves `prose-wasm`.
    """
    press  = {step["name"]: step for step in JOBS["press"]["steps"]}
    module = {
        step["name"]: step
        for step in load(".github/workflows/module.yml")["jobs"]["module"]["steps"]
    }
    tools = (
        "rust mr-boxington aqua:jqlang/jq aqua:WebAssembly/binaryen "
        "github:wasm-bindgen/wasm-bindgen agent-browser bun node"
    )
    assert press["Provision Cargo"]["with"] == {
        "save"       : "false",
        "shared-key" : "prose-debug",
        "tools"      : f"{tools} aqua:lycheeverse/lychee"
    }
    assert module["Provision Cargo"]["with"] == {
        "shared-key" : "prose-wasm",
        "tools"      : tools
    }


def test_provision_cargo_isolates_warm_and_readonly_keys():
    """
    Asserts that `provision-cargo` isolates `save == 'false'` cache keys
    from the `warm-` keys `restore-keys` searches and uses `target` mode.
    """
    steps = {
        step["name"]: step
        for step in load(".github/actions/provision-cargo/action.yml")["runs"]["steps"]
    }
    mbx = steps["Restore the mbx cache"]
    assert "env" not in mbx
    assert mbx["with"]["backend"] == (
        "${{ inputs.shared-key == '' && 'local' || 'github' }}"
    )
    assert mbx["with"]["empty-volume-fallback"] == "false"
    assert mbx["with"]["github-cache-mode"] == "target"
    assert "'ro-' || 'warm-'" in mbx["with"]["cache-key"]
    assert "mbx-${{ runner.os }}-warm-${{ inputs.shared-key }}-" in mbx["with"][
        "restore-keys"
    ]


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


def test_the_deploy_workflow_returns_the_preview_address():
    """
    Pins that `deploy.yml` returns the address its preview published to the
    workflow calling it, whose summary links it.
    """
    flow = load_yaml((ROOT / ".github/workflows/deploy.yml").read_text(), BaseLoader)
    assert flow["on"]["workflow_call"]["outputs"] == {
        "url": {"value": "${{ jobs.preview.outputs.url }}"}
    }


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


def test_the_preview_waits_on_press_alone():
    """
    Asserts that the pull request preview reads only the pressed bundle.
    """
    assert JOBS["preview"]["needs"] == "press"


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
    after it lists them even once the task failed.
    """
    flow  = load(f".github/workflows/{workflow}.yml")
    steps = flow["jobs"]["check" if workflow == "ci" else "checks"]["steps"]
    run   = next(step for step in steps if "--report-file" in step.get("run", ""))
    after = steps[steps.index(run) + 1]
    assert run["run"].startswith('mise run -c --report-file "$REPORT" ')
    assert after["run"] == "mise run gha:brief tasks"
    assert after["if"] == "${{ !cancelled() }}"
    assert run["env"]["REPORT"] == "${{ runner.temp }}/tasks.json"
    assert after["env"] == {
        "REPORT" : "${{ runner.temp }}/tasks.json",
        "ROW"    : "${{ matrix.name }}"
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
    assert steps["Build the site and check internal links"]["env"] == {
        "GITHUB_TOKEN": "${{ github.token }}"
    }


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
        param([], {}, 0, [], id="passed"),
        param(
            [],
            {"deploy": "success"},
            0,
            ["", f"**Preview** at *[{URL}]({URL})*."],
            id = "previewed"
        ),
        param(
            ["🪻 Corpus / 🦋 Delta"],
            {"corpus": "failure"},
            0,
            [*TABLE, f"| [🪻 Corpus / 🦋 Delta]({PAGE}) | ➖ failure, reports only |"],
            id = "delta-only"
        ),
        param(
            ["🪻 Corpus / ⚓ Settle"],
            {"corpus": "failure"},
            1,
            [*TABLE, f"| [🪻 Corpus / ⚓ Settle]({PAGE}) | ❌ failure |"],
            id = "check-failed"
        ),
        param(
            [],
            {"corpus": "failure"},
            1,
            [*TABLE, "| corpus | ❌ failure |"],
            id = "failure-unlisted"
        ),
        param(
            ["🪻 Corpus / 🦋 Delta"],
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
            ["🪻 Corpus / 🦋 Delta"],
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
            ["🪶 Format"],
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
            [],
            {"corpus": "cancelled"},
            1,
            [*TABLE, "| corpus | ❌ cancelled |"],
            id = "cancelled"
        ),
        param(
            [],
            {"corpus": "skipped"},
            1,
            [*TABLE, "| corpus | ❌ skipped |"],
            id = "chosen-but-skipped"
        ),
        param([], {"plan": "failure"}, 1, [], id="choice-failed")
    ]
)
@mark.usefixtures("gate")
def test_the_pull_request_gate_reads_every_job_of_the_run(
    capsys      : CaptureFixture[str],
    code        : int,
    jobs        : list[str],
    lines       : list[str],
    monkeypatch : MonkeyPatch,
    results     : dict[str, str],
    task        : Callable[[str], ModuleType]
):
    """
    Pins that the one gate fails on a failed job, a failure it cannot name,
    a cancelled or chosen set that never ran, or a failed choice, that the
    delta alone decides nothing, and that a set the paths leave out passes.
    Pins as well that its summary links each failed job, names each set no
    listed job accounts for, and links the preview where one published.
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
        lambda: [{"name": name, "result": "failure", "url": PAGE} for name in jobs]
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


@mark.parametrize(
    "workflow",
    [
        job["uses"].removeprefix("$/")
        for job in load(".github/workflows/ci.yml")["jobs"].values()
        if "uses" in job
    ]
)
def test_a_called_workflow_leaves_the_summary_to_the_run_calling_it(workflow: str):
    """
    Pins that the last job of each workflow `ci.yml` calls runs off a pull
    request alone, whatever the jobs before it returned.
    """
    assert load(workflow)["jobs"]["gate"]["if"] == (
        "${{ always() && github.event_name != 'pull_request' && "
        "!github.event.pull_request.draft }}"
    )


def test_validate_starts_without_the_sdist_and_publish_waits_on_every_artifact():
    """
    Asserts that the smoke test waits on the wheels alone while the publish
    job still waits on every wheel, the sdist, and the smoke test.
    """
    assert "sdist" not in RELEASE["validate"]["needs"]
    assert set(RELEASE["publish"]["needs"]) == {"build", "sdist", "validate"}
