"""
Checks that a rejected stage never replaces a working WebAssembly bundle,
and that the task installs the site dependencies its smoke test runs on.
"""

from collections.abc import Callable
from pathlib         import Path
from pytest          import mark
from subprocess      import run

TASK = Path(__file__).resolve().parents[3] / ".mise/tasks/wasm/pack"


@mark.parametrize("failure", ["", "wasm-opt", "vitest"])
def test_publication_waits_for_smoke(
    failure  : str,
    stand_in : Callable[..., Path],
    workdir  : Callable[..., Path]
):
    """
    Stages both feature selections once `site:bake` has run, preserving the
    prior bundle on failure and replacing the whole directory on success.
    """
    root = workdir({"site/public/wasm/prior": "working"})
    stand_in("cargo", 'echo \'{"target_directory":"target"}\'\n')
    stand_in(
        "wasm-bindgen",
        'mkdir -p "$3"\n'
        "for file in prose_wasm.js prose_wasm.d.ts prose_wasm_bg.wasm "
        'prose_wasm_bg.wasm.d.ts; do echo staged > "$3/$file"; done\n'
    )
    stand_in("mise", '[ "$*" = "run site:bake" ] && touch baked\n')
    stand_in("playwright", 'echo "Install location: $PWD/chromium"\n')
    for tool in ("wasm-opt", "vitest"):
        stand_in(tool, f"exit {int(failure == tool)}\n")

    result = run([TASK], capture_output=True, text=True)
    assert result.returncode == int(bool(failure)), result.stderr
    assert (root / "baked").exists()
    public = root / "site/public/wasm"
    if failure:
        assert (public / "prior").read_text() == "working"
    else:
        assert {file.name for file in public.iterdir()} == {
            "prose_wasm.d.ts", "prose_wasm.js",
            "prose_wasm_bg.wasm", "prose_wasm_bg.wasm.d.ts"
        }
    assert not list((root / ".cache/wasm").iterdir())
