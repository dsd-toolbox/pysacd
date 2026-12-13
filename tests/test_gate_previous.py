"""tools/gate_previous.py: the gate's PREVIOUS is the newest final release at or below pyproject's version."""

import contextlib
import io
import json
import os
import runpy
import tempfile
import unittest
import urllib.request
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parents[1]
SCRIPT = str(ROOT / "tools" / "gate_previous.py")


class FakeResponse(io.BytesIO):
    def __enter__(self):
        return self

    def __exit__(self, *exc):
        return False


def previous(version: str, releases: list[str]) -> str:
    """Run the script in a temp directory whose pyproject.toml says `version`; return what it prints."""
    body = json.dumps({"releases": {r: [] for r in releases}}).encode()
    out = io.StringIO()
    old = os.getcwd()
    with tempfile.TemporaryDirectory() as d:
        Path(d, "pyproject.toml").write_text(f'[project]\nname = "pysacd"\nversion = "{version}"\n')
        os.chdir(d)
        try:
            with mock.patch.object(urllib.request, "urlopen", lambda url: FakeResponse(body)), \
                    contextlib.redirect_stdout(out):
                runpy.run_path(SCRIPT, run_name="__main__")
        finally:
            os.chdir(old)
    return out.getvalue().strip()


class GatePrevious(unittest.TestCase):
    def test_newest_at_or_below_current(self):
        self.assertEqual(previous("0.6.0", ["0.4.0", "0.5.2", "0.6.0", "0.7.0"]), "0.6.0")

    def test_compares_numerically_not_as_text(self):
        self.assertEqual(previous("0.10.0", ["0.9.0", "0.10.0", "0.2.0"]), "0.10.0")
        self.assertEqual(previous("0.10.1", ["0.9.9", "0.10.0"]), "0.10.0")

    def test_prereleases_are_ignored(self):
        self.assertEqual(previous("0.6.1", ["0.6.0", "0.6.1rc1", "0.6.1.dev3", "0.6.1a2"]), "0.6.0")

    def test_current_version_with_suffix(self):
        self.assertEqual(previous("0.6.1rc1", ["0.5.0", "0.6.1"]), "0.6.1")

    def test_nothing_at_or_below_fails(self):
        with self.assertRaises(ValueError):
            previous("0.1.0", ["0.2.0"])


if __name__ == "__main__":
    unittest.main()
