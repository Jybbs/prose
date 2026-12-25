"""
Checks which cache entries the `gha:prune` task deletes.
"""

from collections.abc import Callable
from json            import dumps
from pathlib         import Path
from pytest          import MonkeyPatch
from shlex           import quote
from subprocess      import run

TASK = Path(__file__).resolve().parents[3] / ".mise/tasks/gha/prune"


def test_prune_keeps_the_newest_entry_of_each_read_group(
    monkeypatch : MonkeyPatch,
    stand_in    : Callable[..., Path],
    tmp_path    : Path
):
    """
    Pins that commit ids are left out of a group's name wherever they sit,
    that a key holding none is grouped by all but its last part, and that a
    read-only entry goes even where it is the newest of its group.
    """
    old, new = "a" * 40, "b" * 40
    keys     = [
        f"mbx-Linux-warm-x-{sha}{suffix}"
        for sha in (old, new)
        for suffix in ("", f"-incremental-{sha}", "-source-times")
    ]
    keys.append(f"mbx-Linux-ro-x-{new}")
    keys.extend(f"wasm-module-Linux-{digest * 64}" for digest in "cd")
    listed = "\n".join(
        dumps(
            {
                "created_at"    : index,
                "id"            : index,
                "key"           : key,
                "size_in_bytes" : 1
            }
        )
        for index, key in enumerate(keys)
    )
    deleted = tmp_path / "deleted"
    stand_in(
        "gh",
        'case "$*" in\n'
        f'  *DELETE*) echo "${{4##*/}}" >> {quote(str(deleted))} ;;\n'
        f"  *) echo {quote(listed)} ;;\n"
        "esac\n"
    )

    monkeypatch.setenv("GITHUB_REPOSITORY", "owner/repo")

    run([TASK], check=True)

    assert sorted(deleted.read_text().split()) == ["0", "1", "2", "6", "7"]
