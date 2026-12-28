#!/usr/bin/env -S uv run --script
# MISE description="Render a workflow step summary and exit with its gate verdict"
# /// script
# requires-python = ">=3.11"
# dependencies = ["jinja2==3.1.6", "markupsafe==3.0.4"]
# ///
"""
Renders a Prose step summary and gates the workflow's exit code.

Every gate but `draft` passes `NEEDS`, which is the workflow's `needs`
context as JSON. A job's result is `NEEDS[job]["result"]` and its outputs
sit under `NEEDS[job]["outputs"]`.

Subcommands:
    ci      : Renders the pull request's one gate summary. Reads `NEEDS`,
              `GH_TOKEN`, and the GitHub-runner defaults, and lists
              the run's jobs from GitHub, those of each called workflow
              included. Exits 0 when the checks were chosen, every skipped
              set is one the choice gave `false`, and no job failed or was
              cancelled, a failed delta reporting without gating.
    corpus  : Renders the Corpus gate summary. Reads the result of every job
              the corpus workflow's gate depends on, plus the GitHub-runner
              defaults. Exits 0 when every job that ran succeeded.
    deploy  : Renders the Deploy gate summary. Reads the `checks`, `shared`,
              `browser`, `press`, `render`, `sweep`, and `fit` results,
              the `deploy` and `preview` results and `url` outputs, and the
              GitHub-runner defaults. Exits 0 when the checks succeeded and
              the one publishing job that ran did too.
    draft   : Renders the Draft summary. Reads `DRAFT_STATE`, `DRAFT_URL`,
              and `VERSION`, plus the GitHub-runner defaults.
    release : Renders the Release gate summary. Reads the `build`, `sdist`,
              `validate`, and `publish` results plus the GitHub-runner
              defaults. Exits 0 when every required job succeeded, where
              `publish` is required on a tag run alone.
    tasks   : Renders the task table of one CI row. Reads `REPORT`, the JSON
              report `mise run --report-file` wrote, and `ROW`, the row's
              name, and renders nothing where the run wrote no report.
    warm    : Renders the Warm gate summary. Reads the result of every job
              the warm workflow's gate depends on, plus the GitHub-runner
              defaults. Exits 0 when each succeeded.

Each subcommand renders into `$GITHUB_STEP_SUMMARY` when it is set, stdout
otherwise.
"""

from jinja2     import Environment, FileSystemLoader
from json       import loads as json_loads
from os         import environ
from pathlib    import Path
from re         import match
from subprocess import check_output
from sys        import argv
from tomllib    import loads

MARKS = {"failed": "❌", "passed": "✅"}


class Summary:
    """
    Renders a Prose workflow step summary.
    """

    def __init__(self):
        """
        Builds the summary from the run's environment, pointing a template
        loader at `.github/scripts/templates/` and declaring the ref, the
        tag flag, and the links the templates read as globals.
        """
        self.here = Path(".github/scripts")

        ref  = environ["REF"]
        repo = environ["GITHUB_REPOSITORY"]
        sha  = environ["SHA"]
        base = f"{environ['GITHUB_SERVER_URL']}/{repo}"

        self.is_tag = environ.get("GITHUB_REF_TYPE") == "tag"
        self.needs  = json_loads(environ.get("NEEDS", "{}"))
        self.env    = Environment(
            keep_trailing_newline = True,
            loader                = FileSystemLoader(self.here / "templates"),
            lstrip_blocks         = True,
            trim_blocks           = True
        )
        self.env.globals.update(
            codecov_url = f"https://app.codecov.io/gh/{repo}/commit/{sha}",
            commit_link = f"[`{sha[:7]}`]({base}/commit/{sha})",
            is_tag      = self.is_tag,
            pypi_url    = f"https://pypi.org/project/prose-formatter/{ref}/",
            ref         = ref,
            tag_link    = f"[`{ref}`]({base}/releases/tag/{ref})"
        )

    def _emit(self, name: str, **context):
        """
        Renders the `name` template into `$GITHUB_STEP_SUMMARY`, or to
        stdout when it is unset.
        """
        text = self.env.get_template(f"{name}-summary.md.j2").render(**context)

        if path := environ.get("GITHUB_STEP_SUMMARY"):
            with open(path, "a", encoding="utf-8") as f:
                f.write(text)
        else:
            print(text, end = "")

    def _failed(self, *jobs: str) -> bool:
        """
        Reports whether any of the `jobs` ended in anything other than
        success.
        """
        return any(self._result(job) != "success" for job in jobs)

    def _gate(self, name: str, *jobs: str, **context):
        """
        Renders the `name` template and exits with the verdict of the
        `jobs`.
        """
        verdict = self._failed(*jobs)

        self._emit(name, check_mark = "❌" if verdict else "✅", **context)
        raise SystemExit(verdict)

    def _output(self, job: str, name: str) -> str:
        """
        Reads the `job`'s `name` output, empty when the job declared none.
        """
        return self.needs[job].get("outputs", {}).get(name, "")

    def _result(self, job: str) -> str:
        """
        Reads the result the `job` finished with.
        """
        return self.needs[job]["result"]

    def _row(self, job: str, names: dict[str, str]) -> dict:
        """
        Builds the mark and the name one corpus row shows.

        Args:
            job   : The job id whose row to build.
            names : Each job's declared name keyed by job id.
        """
        return {
            "mark" : {"skipped": "➖", "success": "✅"}.get(self._result(job), "❌"),
            "name" : names.get(job, "").split("${{")[0].strip() or job.capitalize()
        }

    def ci(self):
        """
        Renders the pull request's gate summary and exits with its verdict.
        A called workflow's result folds its jobs into one, so each job is
        read from GitHub and placed in the set of checks whose name opens
        its own, or in `check` where none does. A set that failed or was
        cancelled with no job listed to account for it fails as well, and
        so does a skipped set the choice did not give `false`, the choice
        itself included. A failed delta reports without gating and accounts
        for a failed corpus, never for a cancelled one, whereas a cancelled
        delta fails like any other job.
        """
        sets, sweeps = (
            corpus_jobs(Path(path).read_text(encoding="utf-8"))[0]
            for path in (".github/workflows/ci.yml", ".github/workflows/corpus.yml")
        )
        owners = {name: job for job, name in sets.items()}
        failed = [
            job | {
                "informs" : job["name"].endswith(f" / {sweeps['delta']}")
                            and job["result"] == "failure",
                "set"     : owners.get(job["name"].split(" / ")[0], "check")
            }
            for job in run_jobs()
            if job["result"] not in (None, "neutral", "skipped", "success")
        ]
        accounted = {
            job["set"] for job in failed
            if not job["informs"] or self._result(job["set"]) == "failure"
        }
        unrun = [
            {"name": job, "result": self._result(job), "url": ""}
            for job in self.needs
            if self._output("plan", job) != "false" and self._result(job) == "skipped"
            or self._result(job) in ("cancelled", "failure") and job not in accounted
        ]

        verdict = bool(unrun) or any(not job["informs"] for job in failed)
        self._emit(
            "ci",
            check_mark = "❌" if verdict else "✅",
            failed     = failed + unrun,
            url        = self.needs["deploy"].get("outputs", {}).get("url", "")
        )
        raise SystemExit(verdict)

    def corpus(self):
        """
        Renders the Corpus gate summary and exits with the verdict of every
        job the workflow's gate depends on, read off the workflow itself.
        """
        workflow      = Path(".github/workflows/corpus.yml").read_text(encoding="utf-8")
        names, needed = corpus_jobs(workflow)

        self._gate(
            "corpus",
            *[job for job in needed if self._result(job) != "skipped"],
            sweeps = [self._row(job, names) for job in needed]
        )

    def deploy(self):
        """
        Renders the Deploy gate summary and exits with the deploy verdict.
        """
        stages = {
            "checks"  : "Checks",
            "shared"  : "Checks",
            "browser" : "Browser",
            "press"   : "Press",
            "render"  : "Render",
            "sweep"   : "Axe or Handle",
            "fit"     : "Squeeze"
        }
        publishers = ("deploy", "preview")
        results    = {self._result(job) for job in publishers}
        published  = "success" in results and not {"cancelled", "failure"} & results
        stage      = next((s for job, s in stages.items() if self._failed(job)), "")

        url = next(
            (u for job in publishers if (u := self._output(job, "url"))),
            ""
        )

        self._emit(
            "deploy",
            check_mark = "✅" if published and not stage else "❌",
            stage      = stage or ("" if published else "Publish"),
            url        = url if published and not stage else ""
        )
        raise SystemExit(bool(stage) or not published)

    def draft(self):
        """
        Renders the Draft summary across the created, refreshed, and
        published states, and a run that wrote no draft.
        """
        self._emit(
            "draft",
            draft_url = environ.get("DRAFT_URL", ""),
            state     = environ.get("DRAFT_STATE", ""),
            version   = environ["VERSION"]
        )

    def release(self):
        """
        Renders the Release gate summary and exits with the pipeline
        verdict.
        """
        artifacts = [
            {
                "label"  : p["label"],
                "mark"   : "✅" if any(Path("dist").glob(p["pattern"])) else "❌",
                "target" : f"`{p['target']}`" if p.get("target") else "—"
            }
            for p in loads((self.here / "platforms.toml").read_text())["platforms"]
        ]

        prepub_failed = self._failed("build", "sdist", "validate")
        published     = not self._failed("publish")

        self._emit(
            "release",
            platforms     = artifacts,
            prepub_failed = prepub_failed,
            published     = published
        )

        raise SystemExit(prepub_failed or self.is_tag and not published)

    def tasks(self):
        """
        Renders every task the row's `mise run` scheduled with the status
        and duration its report records, reading the report at `$REPORT` and
        rendering nothing when the run ended before writing one.
        """
        if not (path := Path(environ["REPORT"])).is_file():
            return

        self._emit(
            "tasks",
            row   = environ["ROW"],
            tasks = [
                {
                    "mark"   : MARKS.get(task["status"], "➖"),
                    "name"   : " ".join([task["name"], *task["args"]]),
                    "status" : task["status"].replace("_", " "),
                    "time"   : (
                        f"{task['duration_ms'] / 1000:.1f}s"
                        if task["duration_ms"] is not None else "—"
                    )
                }
                for task in json_loads(path.read_text(encoding="utf-8"))["tasks"]
            ]
        )

    def warm(self):
        """
        Renders the Warm gate summary and exits with the cache-warm verdict.
        """
        self._gate("warm", *self.needs)


def _unquote(value: str) -> str:
    """
    Strips a leading YAML anchor, surrounding quotes, or trailing comment
    from one scalar value.
    """
    text = value.strip()
    if text.startswith("&"):
        _, _, text = text.partition(" ")
        text       = text.lstrip()
    if len(text) >= 2 and text[0] == text[-1] and text[0] in ("'", '"'):
        return text[1:-1]
    return text.split(" #", 1)[0].strip()


def corpus_jobs(workflow: str) -> tuple[dict[str, str], list[str]]:
    """
    Reads each job's `name` and the `gate` job's `needs` list from a
    workflow's top-level `jobs:` mapping without an external YAML parser.
    """
    in_jobs                 = False
    current                 = ""
    reading_needs           = False
    names  : dict[str, str] = {}
    needed : list[str]      = []

    for line in workflow.splitlines():
        if not line.strip() or line.lstrip().startswith("#"):
            continue

        indent = len(line) - len(line.lstrip(" "))
        if indent == 0:
            in_jobs       = match(r"^jobs\s*:\s*(?:#.*)?$", line) is not None
            current       = ""
            reading_needs = False
            continue
        if not in_jobs:
            continue

        if indent == 2 and (found := match(r"^  ([A-Za-z0-9_-]+)\s*:", line)):
            current       = found.group(1)
            reading_needs = False
            continue

        if reading_needs:
            if indent > 4 and (item := match(r"^\s+-\s+(.+)$", line)):
                needed.append(_unquote(item.group(1)))
                continue
            reading_needs = False

        if indent != 4 or not current:
            continue

        if found := match(r"^    name\s*:\s*(.*)$", line):
            names[current] = _unquote(found.group(1))
        elif current == "gate" and (found := match(r"^    needs\s*:\s*(.*)$", line)):
            raw = found.group(1).strip()
            if not raw:
                reading_needs = True
            elif raw.startswith("[") and raw.endswith("]"):
                needed = [
                    _unquote(item) for item in raw[1:-1].split(",") if item.strip()
                ]
            else:
                needed = [_unquote(raw)]

    return names, needed


def run_jobs() -> list[dict]:
    """
    Lists the name, result, and page of each job of this workflow run, as
    its latest attempt left them.
    """
    listed = check_output(
        [
            "gh", "api", "--jq",
            ".jobs[] | {name, result: .conclusion, url: .html_url}", "--paginate",
            f"repos/{environ['GITHUB_REPOSITORY']}/actions/runs/"
            f"{environ['GITHUB_RUN_ID']}/jobs?per_page=100"
        ],
        text = True
    )
    return [json_loads(line) for line in listed.splitlines()]


if __name__ == "__main__":

    if (cmd := argv[1]) not in {n for n in vars(Summary) if not n.startswith("_")}:
        raise SystemExit(f"unknown subcommand: {cmd}")
    getattr(Summary(), cmd)()
