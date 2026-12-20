"""
Checks Playwright revision selection independently of the system packages.
"""

from collections.abc import Callable
from pathlib         import Path
from subprocess      import run


def test_installs_only_the_missing_browser_revision(
    stand_in : Callable[..., Path],
    workdir  : Callable[..., Path]
):
    """
    Chromium is complete and an older WebKit is present beside a partial
    download. Only the WebKit revision on the current plan needs an install.
    """
    workdir(
        {
            "chrome 1/INSTALLATION_COMPLETE": "",
            "chrome 1/chrome-headless-shell-linux64/chrome-headless-shell": "",
            "webkit-1/INSTALLATION_COMPLETE" : "",
            "webkit-2/partial"               : ""
        }
    )
    stand_in(
        "playwright",
        'case "$*" in\n'
        '  *--dry-run*chromium) echo "  Install location:  $PWD/chrome 1" ;;\n'
        '  *--dry-run*webkit) echo "  Install location:  $PWD/webkit-2" ;;\n'
        '  *) echo "$*" ;;\n'
        "esac\n"
    )
    finished = run(
        [
            "bash",
            "-euc",
            'source "$MISE_PROJECT_ROOT/.mise/lib/browsers.bash"\n'
            "install_browsers chromium webkit\n"
            'test -f "$PROSE_CHROMIUM"'
        ],
        capture_output = True,
        check          = True,
        text           = True
    )
    assert finished.stdout == "install --only-shell webkit\n"
