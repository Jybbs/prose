"""
Pins that `lock:audit` fails on an advisory against a pinned tool or a
site package and on an unchecked tool, sets an advisory aside through
`AUDIT_IGNORE` only while it names no patched release, and reads only the
tools the project config pins.
"""

from collections.abc import Callable
from json            import dumps
from pathlib         import Path
from pytest          import MonkeyPatch, fixture, raises
from subprocess      import CompletedProcess, run
from sys             import executable
from types           import ModuleType

ROOT = Path(__file__).resolve().parents[3]
TASK = ROOT / ".mise/tasks/lock/audit.py"
BUN  = "printf '%s' \"$PACKAGES\"; exit 1\n"
GH   = '[ "$*" = "api /advisories/GHSA-1" ] && printf \'%s\' "$ADVISORY"\n'
MISE = """
case "$1" in
  ls)    [ "$*" = "ls --local --json" ] && printf '%s' "$LISTED" ;;
  audit) printf '%s\\n' "$*" > "$CALLS"; printf '%s' "$ADVISED"; exit 1 ;;
esac
"""
RELEASE = {
    "tool"    : "python",
    "version" : "3.15.2",
    "id"      : "CVE-2026-1",
    "aliases" : ["BIT-python-2026-1"],
    "summary" : "A flaw",
    "fixed"   : []
}


@fixture
def audited(
    monkeypatch : MonkeyPatch,
    stand_in    : Callable[..., Path],
    tmp_path    : Path
) -> Callable[..., CompletedProcess]:
    """
    Writes a stand-in `mise`, `bun`, and `gh` printing the reports the case
    sets and a config carrying its `AUDIT_IGNORE`, then returns a function
    running `lock:audit` against them.
    """
    stand_in(
        "uv",
        '[ "$1" = audit ] || exec "$PYTHON" "$3"\n'
        '[ "$*" = "audit --locked --project crate" ]\n'
    )
    monkeypatch.setenv("PYTHON", executable)
    stand_in("mise", MISE)
    stand_in("bun", BUN)
    stand_in("gh", GH)

    def run_audit(
        *,
        advisory  : str | None        = "0.7.5",
        found     : list[dict] | None = None,
        ignore    : str               = "",
        packages  : dict | None       = None,
        unchecked : list[dict] | None = None
    ) -> CompletedProcess:
        """
        Writes the case's config and reports, then runs the task once.
        """
        (root := tmp_path / "root" / ".mise").mkdir(exist_ok=True, parents=True)
        (tmp_path / "root/site").mkdir(exist_ok=True)
        (root / "config.toml").write_text(
            f'[vars]\nAUDIT_IGNORE = """\n{ignore}"""\n',
            encoding = "utf-8"
        )
        monkeypatch.setenv("LISTED", dumps({"python": [{"version": "3.15.2"}]}))
        monkeypatch.setenv(
            "ADVISED",
            dumps({"vulnerabilities": found or [], "unchecked": unchecked or []})
        )
        monkeypatch.setenv("CALLS", str(tmp_path / "calls"))
        monkeypatch.setenv("PACKAGES", dumps(packages or {}))
        monkeypatch.setenv(
            "ADVISORY",
            dumps(
                {
                    "vulnerabilities": [
                        {
                            "package"               : {"name": "fflate"},
                            "first_patched_version" : advisory
                        },
                        {
                            "package"               : {"name": "fflate-cli"},
                            "first_patched_version" : "9.9.9"
                        }
                    ]
                }
            )
        )
        return run([TASK], capture_output=True, cwd=root.parent, text=True)

    return run_audit


@fixture
def audit(task: Callable[[str], ModuleType]) -> ModuleType:
    """
    Loads the `lock:audit` script as a module.
    """
    return task("lock/audit")


def test_audit_fails_an_ignored_advisory_that_gains_a_patched_release(
    audited: Callable[..., CompletedProcess]
):
    """
    Pins that an ignored advisory naming a fixed release fails, naming the
    entry to delete and the release to lift to.
    """
    finished = audited(
        found  = [RELEASE | {"fixed": ["3.15.3"]}],
        ignore = "CVE-2026-1 No fix\n"
    )

    assert finished.returncode != 0
    assert "delete the AUDIT_IGNORE entry CVE-2026-1" in finished.stderr
    assert "lift python@3.15.2 to 3.15.3" in finished.stderr


def test_audit_fails_on_a_package_advisory_and_names_its_patched_release(
    audited: Callable[..., CompletedProcess]
):
    """
    Pins that an advisory `bun audit` reports fails, naming the release the
    GitHub advisory record gives, whatever bound its range ends on.
    """
    packages = {
        "fflate": [
            {
                "url"                 : "https://github.com/advisories/GHSA-1",
                "title"               : "Loops",
                "vulnerable_versions" : ">=0.7.0 <=0.7.4"
            }
        ]
    }
    finished = audited(packages=packages)

    assert finished.returncode != 0
    assert "GHSA-1 against fflate" in finished.stderr
    assert "(patched in 0.7.5)" in finished.stderr


def test_audit_fails_on_a_tool_that_prints_no_report(audit: ModuleType):
    """
    Pins that a command exiting with no JSON on stdout stops the task rather
    than reading as a clean report.
    """
    with raises(SystemExit, match="failed"):
        audit.output(["sh", "-c", "echo broken >&2; exit 2"])


def test_audit_fails_on_an_advisory_naming_no_patched_release(
    audited: Callable[..., CompletedProcess]
):
    """
    Pins that an unlisted advisory with no fixed release fails and says so.
    """
    finished = audited(found=[RELEASE])

    assert finished.returncode != 0
    assert "no patched release" in finished.stderr


def test_audit_fails_on_an_advisory_the_ignore_list_leaves_out(
    audited: Callable[..., CompletedProcess]
):
    """
    Pins that an unlisted advisory fails, naming its id and its subject.
    """
    finished = audited(found=[RELEASE | {"fixed": ["3.15.3"]}])

    assert finished.returncode != 0
    assert "CVE-2026-1 against python@3.15.2" in finished.stderr
    assert "patched in 3.15.3" in finished.stderr


def test_audit_fails_on_an_ignore_entry_with_no_reason(
    audited: Callable[..., CompletedProcess]
):
    """
    Pins that an `AUDIT_IGNORE` line holding only an id stops the task,
    naming the entry.
    """
    finished = audited(ignore="CVE-2026-1\n")

    assert finished.returncode != 0
    assert "AUDIT_IGNORE entry CVE-2026-1 gives no reason" in finished.stderr


def test_audit_fails_on_an_unchecked_tool_and_names_its_version(
    audited: Callable[..., CompletedProcess]
):
    """
    Pins that a tool `mise audit` lists as unchecked fails, and that an
    `AUDIT_IGNORE` entry naming the tool passes it.
    """
    unchecked = [{"tool": "rust", "version": "1.100.0"}]

    assert "rust@1.100.0 is unchecked" in audited(unchecked=unchecked).stderr
    assert audited(ignore="rust No source\n", unchecked=unchecked).returncode == 0


def test_audit_passes_an_ignored_advisory_naming_no_patched_release(
    audited: Callable[..., CompletedProcess]
):
    """
    Pins that an alias in `AUDIT_IGNORE` sets an advisory aside while its
    report lists no fixed release.
    """
    assert audited(found=[RELEASE], ignore="BIT-python-2026-1 No fix\n").returncode == 0


def test_audit_passes_an_ignored_package_advisory_naming_no_patched_release(
    audited: Callable[..., CompletedProcess]
):
    """
    Pins that an ignored `bun audit` advisory passes while its GitHub record
    names no first patched release for the package.
    """
    packages = {
        "fflate": [
            {
                "url"                 : "https://github.com/advisories/GHSA-1",
                "title"               : "Loops",
                "vulnerable_versions" : ">=0.7.0"
            }
        ]
    }
    finished = audited(advisory=None, ignore="GHSA-1 No fix\n", packages=packages)

    assert finished.returncode == 0


def test_audit_passes_with_no_advisory(audited: Callable[..., CompletedProcess]):
    """
    Pins that a clean report from both audits passes.
    """
    assert audited().returncode == 0


def test_audit_reads_only_the_tools_the_project_config_lists(
    audited  : Callable[..., CompletedProcess],
    tmp_path : Path
):
    """
    Pins that `mise audit` receives exactly the tools `mise ls --local`
    lists, so a tool from a global config stays out.
    """
    audited()
    assert (tmp_path / "calls").read_text().strip() == "audit --json python@3.15.2"
