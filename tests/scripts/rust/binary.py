"""
Pins the `cargo build` run of `rust:binary`.
"""

from collections.abc import Callable


def test_binary_builds_the_prose_binary_alone(workspace_task: Callable[..., list[str]]):
    """
    Pins that the task builds the `prose` binary of the `prose` package and
    no other target of the workspace.
    """
    assert workspace_task("binary") == [
        "cargo build --bin prose --locked --package prose --package prose_unify"
    ]
