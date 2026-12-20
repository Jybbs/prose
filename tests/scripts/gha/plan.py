"""
Checks that the subset matrix reads its family names from structured data.
"""

from collections.abc import Callable
from pathlib         import Path
from types           import ModuleType


def test_badges_read_family_metadata(
    task    : Callable[[str], ModuleType],
    workdir : Callable[..., Path]
):
    """
    A family slug can contain a hyphen and its fields can arrive in any
    order.
    """
    workdir(
        {
            "site/.vitepress/lib/shared/families.json":
                '{"new-family":{"label":"New family","warmth":"warm","badge":"🪜"}}'
        }
    )
    assert task("gha/plan").badges() == {"new-family": ("🪜", "New family")}
