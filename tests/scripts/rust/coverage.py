"""
Pins the `cargo llvm-cov` runs of `rust:coverage`.
"""

from collections.abc import Callable


def test_coverage_merges_both_halves_of_the_workspace_into_one_report(
    workspace_task: Callable[..., list[str]]
):
    """
    Pins that the task clears the earlier profiles, measures the workspace
    suite with both proof binaries, includes the vendored and WebAssembly
    tests, and runs eligible doctests outside nextest.
    """
    assert workspace_task("coverage") == [
        "cargo llvm-cov clean --workspace",
        "cargo llvm-cov nextest --no-report --exclude prose_wasm --locked --workspace",
        "cargo llvm-cov nextest --no-report --package prose_wasm --lib --locked "
        "--package annotate-snippets@0.12.18",
        "cargo test --doc --locked --package=prose_harness --package=prose_unify",
        "cargo llvm-cov report --lcov --output-path target/lcov.info"
    ]
