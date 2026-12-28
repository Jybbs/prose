"""
Pins that tasks decide freshness from the contents of their `sources`, so
a branch switch rewriting unchanged files keeps them current, and that a
`restore-wasm` hit returns the job to modification times, since a runner
holds no recorded hashes and hashing would run `wasm:pack` over restored
outputs. Also pins that `wasm:pack` orders itself after `site:bake` without
depending on it, and which tasks declare `sources` and which leave them out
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
    "py:format", "py:lint", "repo:affected", "rust:affected", "rust:deny",
    "rust:format", "rust:wheel", "site:affected", "site:cruft"
]
RUST       = ["@group:rust"]
RUST_GROUP = [
    ".cargo/**/*", ".github/ISSUE_TEMPLATE/unstable-output.yml", ".mise/config.toml",
    ".mise/lib/workspace.bash", "Cargo.lock", "Cargo.toml",
    "corpus/**/*", "crate/**/*", "harness/**/*",
    "site/**/*.md", "tests/rust/**/*", "tests/scripts/fixtures/**/*",
    "unify/**/*", "vendor/**/*",
    "wasm/**/*", "!@gitignore"
]
SITE     = ["@group:crate", "@group:site"]
SKIPPING = {
    "repo:lint"     : ([".github/**/*", ".mise/config.toml"], None),
    "repo:test"     : (["@group:tree"], None),
    "repo:vitest"   : (["@group:tree"], None),
    "rust:build"    : (RUST, ["target/debug/deps/*"]),
    "rust:check"    : (
        ["@group:manifests", "@group:rust", ".mise/mise.lock"],
        None
    ),
    "rust:coverage" : (RUST, ["target/lcov.info"]),
    "rust:cruft"    : (RUST, None),
    "rust:lint"     : (RUST, None),
    "rust:probe"    : (
        ["@group:rust", ".mise/lib/corpus.bash"],
        ["target/probe/deps/*"]
    ),
    "rust:proof"    : (RUST, None),
    "rust:suite"    : (RUST, None),
    "rust:test"     : (RUST, None),
    "rust:unused"   : (RUST, None),
    "site:coverage" : (SITE, [".cache/coverage/site/lcov.info"]),
    "site:draw"     : (
        ["@group:site", "!public/readme/*"],
        ["public/readme/*.svg"]
    ),
    "site:fit"      : (SITE, None),
    "site:links"    : (SITE, None),
    "site:lint"     : (["@group:site"], None),
    "site:record"   : (
        SITE + ["!public/readme/*"],
        ["public/readme/*.gif"]
    ),
    "site:render"   : (SITE, None),
    "site:sweep"    : (
        SITE + ["!{{ env.PROSE_AXE_SHARD | default(value='1/1') }}"],
        None
    ),
    "wasm:lint"     : (["@group:wasm", ".cargo/**/*"], None),
    "wasm:smoke"    : (["@group:site", "@group:wasm"], None)
}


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
    rewrites, or passing with configuration hints a second run would hide,
    declares no `sources`, since a skip would report a stale verdict.
    """
    assert "sources" not in declaration(task)


@mark.parametrize("task", SKIPPING)
def test_tree_task_declares_its_sources_and_outputs(task: str):
    """
    Pins the exact `sources` and `outputs` of each test, check, and build
    task whose result rests on the tree, so an unchanged tree skips its
    rerun, an edit to any input reruns it, and a missing output reruns it.
    """
    sources, outputs = SKIPPING[task]
    declared         = declaration(task)
    assert declared["sources"] == sources
    assert declared.get("outputs") == outputs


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


def test_module_task_waits_for_the_bake_without_depending_on_it():
    """
    Pins that `wasm:pack` names `site:bake` in `wait_for` rather than
    `depends`, so a bake that ran leaves a restored module current.
    """
    declared = declaration("wasm:pack")
    assert declared["wait_for"] == ["site:bake"]
    assert "depends" not in declared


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


def test_rust_group_lists_every_input_the_rust_tasks_read():
    """
    Pins the exact `rust` input group, which covers every workspace member,
    the vendored crates the workspace patches in, the test targets, the
    fixtures the corpus binaries share with `tests/scripts/`, the cargo
    config, and the issue form `form.rs` reads through `include_str!`, so an
    edit to any of them reruns the Rust tasks.
    """
    config = loads((ROOT / ".mise/config.toml").read_text(encoding="utf-8"))
    assert config["task_config"]["input_groups"]["rust"] == RUST_GROUP


def test_unify_changes_invalidate_both_suites():
    """
    The Rust suite and the script checks both read the feature unifier.
    """
    config = loads((ROOT / ".mise/config.toml").read_text(encoding="utf-8"))
    for group in ("rust", "tree"):
        assert "unify/**/*" in config["task_config"]["input_groups"][group]
