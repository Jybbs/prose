"""
Pins that uv manages `crate/` as a virtual project, so a locked `uv sync`
installs the dependency groups alone and leaves the extension to `mise wheel`.
"""

from pathlib import Path
from tomllib import loads

CRATE = Path(__file__).resolve().parents[3] / "crate"


def test_manifest_sets_package_false():
    """
    Sets `package = false` under `[tool.uv]` in `crate/pyproject.toml`.
    """
    manifest = loads((CRATE / "pyproject.toml").read_text())
    assert manifest["tool"]["uv"]["package"] is False


def test_lock_records_crate_as_virtual():
    """
    Records `prose-formatter` as a virtual source in `crate/uv.lock`.
    """
    packages = loads((CRATE / "uv.lock").read_text())["package"]
    (crate,) = (p for p in packages if p["name"] == "prose-formatter")
    assert crate["source"] == {"virtual": "."}
