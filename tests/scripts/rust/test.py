"""
Pins the `cargo nextest run` runs of `rust:test` and the arguments it hands
them.
"""

from collections.abc import Callable
from pytest          import mark, param
from shlex           import join

DOCS = "cargo test --doc --locked --package=prose_harness --package=prose_unify"
RUNS = [
    "cargo nextest run --exclude prose_wasm --locked --workspace",
    "cargo nextest run --locked --package prose_wasm"
]


@mark.parametrize(
    "args",
    [
        param((), id = "no arguments"),
        param(("reflow_parentheses",), id = "filter"),
        param(("name with space",), id = "argument holding a space"),
        param(("--", "--exact", "name"), id = "runner arguments")
    ]
)
def test_test_hands_its_arguments_to_each_cargo_test(
    args           : tuple[str, ...],
    workspace_task : Callable[..., list[str]]
):
    """
    Pins that the workspace run without `prose_wasm` and the `prose_wasm`
    run each take the task's arguments after their own flags, each argument
    holding a space reaching `cargo` whole, and that a run given none passes
    only those flags.
    """
    options  = ("--no-tests=pass", *args) if args else ()
    commands = [join([*run.split(), *options]) for run in RUNS]
    commands.append(join([*DOCS.split(), *args]))

    assert workspace_task("test", *args) == commands
