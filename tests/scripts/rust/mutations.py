"""
Pins that `rust:mutations` checks its variants concurrently, prints each
variant's report whole and in variant order, prints only the defect lines
of a failing variant, and fails where one variant fails.
"""

from collections.abc import Callable
from os              import mkfifo
from pathlib         import Path
from pytest          import MonkeyPatch, mark, param
from subprocess      import run

TASK = Path(__file__).resolve().parents[3] / ".mise/tasks/rust/mutations"

REPORT = "printf 'distinct defects\\nreport %s\\nnote: end\\n' "


def test_mutations_closes_where_no_variant_was_written(
    monkeypatch : MonkeyPatch,
    stand_in    : Callable[..., Path],
    tmp_path    : Path
):
    """
    Pins that a generated set holding no variant prints the closing line and
    exits zero.
    """
    (mutations := tmp_path / "mutations").mkdir()
    (mutations / ".generated").touch()
    monkeypatch.setenv("PROSE_SETTLE_MUTATIONS", str(mutations))
    stand_in("python", 'case "$*" in *sysconfig*) echo /;; *) echo 3.15;; esac\n')

    ran = run([TASK], capture_output=True, text=True)

    assert ran.returncode == 0
    assert "each mutation survives as written" in ran.stdout


@mark.parametrize(
    ("failing", "status"),
    [
        param(False, 0, id = "every variant reports"),
        param(True, 1, id = "a variant failing outside a report")
    ]
)
def test_mutations_prints_each_report_whole_in_variant_order(
    failing     : bool,
    monkeypatch : MonkeyPatch,
    stand_in    : Callable[..., Path],
    status      : int,
    tmp_path    : Path
):
    """
    Pins that a variant finishing after a later one still prints its report
    first, that a variant failing without a report prints its whole log in
    its place, and that the task exits nonzero for such a failure.
    """
    mutations = tmp_path / "mutations"
    for name in ("a", "b"):
        (mutations / name).mkdir(parents=True)
    (mutations / ".generated").touch()
    mkfifo(fifo := tmp_path / "fifo")
    monkeypatch.setenv("FIFO", str(fifo))
    monkeypatch.setenv("PROSE_SETTLE_MUTATIONS", str(mutations))
    stand_in("python", 'case "$*" in *sysconfig*) echo /;; *) echo 3.15;; esac\n')
    stand_in(
        "cargo",
        'case "${PROSE_SETTLE_CORPUS##*/}" in\n'
        f'a) read _ < "$FIFO"; {REPORT}a; exit 1;;\n'
        + (
            'b) echo > "$FIFO"; echo boom; exit 1;;\n'
            if failing
            else f'b) {REPORT}b; echo > "$FIFO"; exit 1;;\n'
        )
        + "esac\n"
    )

    ran = run([TASK], capture_output=True, text=True)

    expected = ["report a", "boom" if failing else "report b"]
    found    = [ran.stdout.find(text) for text in expected]
    assert ran.returncode == status
    assert -1 not in found
    assert found == sorted(found)


def test_mutations_prints_the_defect_lines_alone(
    monkeypatch : MonkeyPatch,
    stand_in    : Callable[..., Path],
    tmp_path    : Path
):
    """
    Pins that the task asks nextest not to indent captured output, so the
    report holds the defect lines between the heading and the first note,
    without nextest's trailer.
    """
    (mutations := tmp_path / "mutations" / "a").mkdir(parents=True)
    (mutations.parent / ".generated").touch()
    monkeypatch.setenv("PROSE_SETTLE_MUTATIONS", str(mutations.parent))
    stand_in("python", 'case "$*" in *sysconfig*) echo /;; *) echo 3.15;; esac\n')
    stand_in(
        "cargo",
        'pad="    "; [ -n "${NEXTEST_NO_OUTPUT_INDENT:-}" ] && pad=\n'
        'for line in "distinct defects" "defect one" "defect two" '
        '"note: end" "Cancelling due to test failure" "Summary 1 failed" '
        '"FAIL corpus"; do echo "$pad$line"; done\n'
        "exit 1\n"
    )

    ran = run([TASK], capture_output=True, text=True)

    assert ran.returncode == 0
    assert ran.stdout.splitlines()[2:-2] == ["defect one", "defect two"]
