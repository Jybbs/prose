"""
Pins which changes since `origin/main` lead `rust:affected` to run the Rust
suite, and the arguments it hands `cargo nextest run`.
"""

from collections.abc import Callable
from pytest          import mark, param
from subprocess      import CompletedProcess

SUITE = [
    "cargo nextest run --bins --exclude prose_wasm --lib --locked --workspace",
    "cargo nextest run --lib --locked --package annotate-snippets@0.12.18"
]
WASM = [*SUITE, "cargo nextest run --locked --package prose_wasm"]


@mark.parametrize(
    ("changed", "commands"),
    [
        param(".cargo/clippy.toml", SUITE, id = "clippy config"),
        param(".cargo/config.toml", SUITE, id = "cargo config"),
        param(".mise/config.toml", SUITE, id = "tool pins"),
        param("Cargo.lock", WASM, id = "workspace lockfile"),
        param("Cargo.toml", WASM, id = "workspace manifest"),
        param("corpus/src/lib.rs", SUITE, id = "corpus"),
        param("crate/src/lib.rs", WASM, id = "crate"),
        param("harness/src/lib.rs", SUITE, id = "harness"),
        param("tests/rust/fixtures/case/input.py", SUITE, id = "fixture"),
        param(
            "tests/scripts/fixtures/delta/record.ndjson",
            SUITE,
            id = "recorded fixture"
        ),
        param(
            "tests/scripts/fixtures/delta/stream.ndjson",
            SUITE,
            id = "streamed fixture"
        ),
        param("tools/bench/src/lib.rs", SUITE, id = "nested member"),
        param("vendor/annotate-snippets/src/lib.rs", SUITE, id = "vendored crate"),
        param("vendor/patched/src/lib.rs", WASM, id = "excluded path dependency"),
        param("tools/core/src/lib.rs", WASM, id = "member reached through crate"),
        param("wasm/src/lib.rs", WASM, id = "wasm")
    ]
)
def test_affected_runs_the_suite_once_a_change_reaches_a_rust_path(
    affected : Callable[..., CompletedProcess],
    changed  : str,
    commands : list[str]
):
    """
    Pins that a change to a Rust source, a workspace member `cargo metadata`
    lists, the integration tests and fixtures under `tests/rust/`, the
    fixtures the corpus binaries share with `tests/scripts/`, the vendored
    crates under `vendor/`, or a file configuring the workspace's build or
    its toolchain runs both `cargo nextest run` commands of `rust:suite`,
    followed by the `prose_wasm` tests only where the change reaches
    `prose_wasm`, a member it depends on outside its dev dependencies, or
    the workspace manifest and lockfile.
    """
    finished = affected(changed, "edited", group="rust")

    assert finished.returncode == 0
    assert finished.stdout.splitlines() == commands


@mark.parametrize(
    "changed",
    [
        param(".cargo/deny.toml", id = "dependency policy"),
        param(".mise/tasks/py/format", id = "task"),
        param("crates/src/lib.rs", id = "prefix"),
        param("site/index.md", id = "site"),
        param("src/Cargo.toml", id = "nested manifest"),
        param("tests/site/support.ts", id = "other suite")
    ]
)
def test_affected_skips_the_suite_where_no_change_reaches_a_rust_path(
    affected : Callable[..., CompletedProcess],
    changed  : str
):
    """
    Pins that a change outside every Rust path, the `cargo-deny` policy
    beside the build configuration, a folder sharing a Rust folder's prefix,
    another suite under `tests`, and a manifest outside the workspace root
    included, runs no `cargo` and exits zero on a line saying so.
    """
    finished = affected(changed, "edited", group="rust")

    assert finished.returncode == 0
    assert finished.stdout == "No Rust file changed since origin/main\n"


def test_affected_fails_where_the_repository_has_no_origin_main(
    affected: Callable[..., CompletedProcess]
):
    """
    Pins that a repository with no `origin/main` to compare against fails
    the task before it runs or skips the suite.
    """
    finished = affected("crate/src/lib.rs", "edited", group="rust", main=False)

    assert finished.returncode != 0
    assert finished.stdout == ""


@mark.parametrize("how", ["committed", "untracked"])
def test_affected_reads_committed_and_untracked_changes(
    affected : Callable[..., CompletedProcess],
    how      : str
):
    """
    Pins that a committed change and a file git does not yet track reach the
    task, as the edit in place every other case makes does.
    """
    assert affected("crate/src/lib.rs", how, group="rust").stdout.splitlines() == WASM


@mark.parametrize(
    ("changed", "how", "upstream"),
    [
        param("crate/target/debug/prose", "ignored", (), id = "ignored file"),
        param(
            "site/index.md",
            "edited",
            ("crate/src/lib.rs",),
            id = "change on origin/main"
        )
    ]
)
def test_affected_skips_the_suite_for_changes_the_branch_did_not_make(
    affected : Callable[..., CompletedProcess],
    changed  : str,
    how      : str,
    upstream : tuple[str, ...]
):
    """
    Pins that a file git ignores and a change `origin/main` gained after the
    branch point reach no Rust path.
    """
    finished = affected(changed, how, group="rust", upstream=upstream)

    assert finished.stdout == "No Rust file changed since origin/main\n"


def test_affected_hands_its_arguments_to_nextest(
    affected: Callable[..., CompletedProcess]
):
    """
    Pins that the arguments the task is given follow the flags of each
    `cargo nextest run` run.
    """
    finished = affected(
        "crate/src/lib.rs",
        "edited",
        "--",
        "--exact",
        "name",
        group = "rust"
    )

    suffix = "--no-tests=pass -- --exact name"
    assert finished.stdout.splitlines() == [f"{line} {suffix}" for line in WASM]
