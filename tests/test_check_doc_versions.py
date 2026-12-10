"""tools/check_doc_versions.py: version claims in the docs must match pyproject.toml and scarletbook.lock."""

import contextlib
import io
import json
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "tools"))

import check_doc_versions as cdv

PYPROJECT = """[project]
name = "x"
version = "1.2.3"
requires-python = ">=3.10"
classifiers = [
  "Programming Language :: Python :: 3.10",
  "Programming Language :: Python :: 3.11",
  "Programming Language :: Python :: 3.12",
]
"""

README = """![py](https://img.shields.io/badge/python-3.10%2B-blue)
Needs Python 3.10+. Tested on Python 3.10 to 3.12.
The pin is 1.0.2.
Install with pip install pysacd==1.2.3.
"""


class CheckDocVersions(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        (self.root / "docs").mkdir()
        self.put("pyproject.toml", PYPROJECT)
        self.put("scarletbook.lock", json.dumps({"version": "1.0.2"}))
        self.put("README.md", README)
        old = cdv.ROOT
        cdv.ROOT = self.root
        self.addCleanup(setattr, cdv, "ROOT", old)

    def put(self, name, text):
        (self.root / name).write_text(text, encoding="utf-8")

    def run_main(self):
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            rc = cdv.main()
        return rc, out.getvalue()

    def test_truth(self):
        self.assertEqual(cdv.truth(), {"version": "1.2.3", "python_min": "3.10", "classifier_min": "3.10",
                                       "python_max": "3.12", "scarletbook": "1.0.2"})

    def test_matching_docs_pass(self):
        rc, out = self.run_main()
        self.assertEqual(rc, 0, out)
        self.assertIn("doc versions match: pysacd 1.2.3, Python 3.10 to 3.12, scarletbook 1.0.2", out)

    def test_wrong_pin_in_docs_is_reported_with_line(self):
        self.put("docs/a.md", "x\nThe pin is 1.0.1.\n")
        rc, out = self.run_main()
        self.assertEqual(rc, 1)
        self.assertIn("docs/a.md:2: scarletbook pin says 1.0.1", out)

    def test_wrong_pinned_release_is_reported(self):
        self.put("README.md", README.replace("pysacd==1.2.3", "pysacd==1.2.2"))
        rc, out = self.run_main()
        self.assertEqual(rc, 1)
        self.assertIn("README.md:4: pinned pysacd release says 1.2.2", out)

    def test_required_pattern_missing_fails(self):
        self.put("README.md", README.replace("The pin is 1.0.2.", "Pinned."))
        rc, out = self.run_main()
        self.assertEqual(rc, 1)
        self.assertIn("scarletbook pin: no sentence matches", out)

    def test_optional_pattern_may_be_absent(self):
        self.put("README.md", README.replace("pysacd==1.2.3", "pysacd"))
        rc, out = self.run_main()
        self.assertEqual(rc, 0, out)

    def test_wrong_tested_range_is_reported(self):
        self.put("docs/a.md", "Tested on Python 3.10 to 3.11.\n")
        rc, out = self.run_main()
        self.assertEqual(rc, 1)
        self.assertIn("tested Python range says 3.10 to 3.11", out)

    def test_classifier_min_must_match_requires_python(self):
        self.put("pyproject.toml", PYPROJECT.replace(">=3.10", ">=3.9"))
        rc, out = self.run_main()
        self.assertEqual(rc, 1)
        self.assertIn("requires-python is >=3.9 but the oldest Python classifier is 3.10", out)

    def test_odd_requires_python_exits(self):
        self.put("pyproject.toml", PYPROJECT.replace(">=3.10", "~=3.10"))
        with self.assertRaises(SystemExit):
            cdv.truth()


if __name__ == "__main__":
    unittest.main()
