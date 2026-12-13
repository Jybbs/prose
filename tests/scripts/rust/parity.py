"""
Pins the two `cargo` runs of `rust:parity`.
"""

from collections.abc import Callable


def test_parity_compiles_the_workspace_tests_first(
    workspace_task: Callable[..., list[str]]
):
    """
    Pins that the task compiles the workspace's tests, whose one printed
    command is the only one it shows, since it filters the output of the
    binary build that follows.
    """
    assert workspace_task("parity") == [
        "cargo test --exclude prose_wasm --locked --no-run --quiet --workspace"
    ]
