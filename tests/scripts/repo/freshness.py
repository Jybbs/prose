"""
Pins that tasks decide freshness from the contents of their `sources`, so
a branch switch rewriting unchanged files keeps them current, and that a
`restore-wasm` hit returns the job to modification times, since a runner
holds no recorded hashes and hashing would run `wasm:pack` over restored
outputs. Also pins which tasks declare `sources` and which leave them out
because their result rests on more than the tree.
"""

from pathlib import Path
from pytest  import mark
from tomllib import loads
from yaml    import safe_load

ROOT    = Path(__file__).resolve().parents[3]
ACTION  = ROOT / ".github/actions/restore-wasm/action.yml"
HASHED  = "MISE_TASK_SOURCE_FRESHNESS_HASH_CONTENTS"
OUTWARD = [
    "py:format", "py:lint", "repo:affected", "rust:affected",
    "rust:deny", "rust:format", "rust:wheel", "site:affected"
]
SKIPPING = [
    "repo:lint", "repo:test", "rust:build", "rust:check", "rust:coverage",
    "rust:lint", "rust:probe", "rust:proof", "rust:suite", "rust:test",
    "rust:unused", "site:coverage", "site:cruft", "site:draw",
    "site:fit", "site:links", "site:lint", "site:record",
    "site:render", "site:sweep", "wasm:lint", "wasm:smoke"
]


def declaration(task: str) -> dict:
    """
    Reads the `#MISE` block of the task's script as the TOML mise parses.
    """
    script = ROOT / ".mise/tasks" / task.replace(":", "/")
    return loads(
        "\n".join(
            line.removeprefix("#MISE ")
            for line in script.read_text(encoding="utf-8").splitlines()
            if line.startswith("#MISE ")
        )
    )


@mark.parametrize("task", OUTWARD)
def test_outward_task_declares_no_sources(task: str):
    """
    Pins that a task reading `origin/main`, the network, or files it
    rewrites declares no `sources`, since a skip would report a stale
    verdict.
    """
    assert "sources" not in declaration(task)


@mark.parametrize("task", SKIPPING)
def test_tree_task_declares_sources(task: str):
    """
    Pins that each test, check, and build task whose result rests on the
    tree declares `sources`, so an unchanged tree skips its rerun.
    """
    assert declaration(task).get("sources")


@mark.parametrize("task", SKIPPING)
def test_source_groups_are_defined(task: str):
    """
    Pins that each `@group:` a task lists in `sources` names a group in the
    mise config's `input_groups`, since an unknown group leaves the task
    watching nothing.
    """
    config = loads((ROOT / ".mise/config.toml").read_text(encoding="utf-8"))
    named  = {
        source.removeprefix("@group:")
        for source in declaration(task)["sources"]
        if source.startswith("@group:")
    }
    assert named <= config["task_config"]["input_groups"].keys()


def test_config_hashes_source_contents():
    """
    Pins that the mise config turns on content hashing for every task.
    """
    config = loads((ROOT / ".mise/config.toml").read_text(encoding="utf-8"))
    assert config["settings"]["task"]["source_freshness_hash_contents"] is True


def test_restore_hit_returns_to_modification_times():
    """
    Pins that the `restore-wasm` step running on a cache hit both stamps the
    restored files and turns content hashing off for the later steps of the
    job, so `wasm:pack` keeps skipping the `prose_wasm` compile.
    """
    steps = safe_load(ACTION.read_text(encoding="utf-8"))["runs"]["steps"]
    stamp = next(step for step in steps if "touch" in step.get("run", ""))
    lines = stamp["run"].splitlines()

    assert stamp["if"] == "${{ steps.entry.outputs.cache-hit == 'true' }}"
    assert f'echo {HASHED}=false >> "$GITHUB_ENV"' in lines
    assert "find site/public/wasm -type f -exec touch {} +" in lines
