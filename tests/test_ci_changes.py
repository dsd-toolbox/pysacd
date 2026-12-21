"""Tests for tools/ci_changes.py: fail-closed docs-only detection."""

import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "tools"))

import ci_changes


class CiChanges(unittest.TestCase):
    def test_doc_only_paths_skip_code_ci(self):
        self.assertFalse(ci_changes.requires_code_ci(["README.md", "docs/ci.md"]))
        self.assertFalse(ci_changes.requires_code_ci(["AGENTS.md", "docs/release-test-plan.md"]))
        self.assertFalse(ci_changes.requires_code_ci(["docs/assets/icon-256.png", "CITATION.cff"]))
        self.assertFalse(ci_changes.requires_code_ci(["COPYING", "licenses/CC-BY-4.0.txt"]))

    def test_mixed_or_code_paths_require_code_ci(self):
        self.assertTrue(ci_changes.requires_code_ci(["README.md", "src/pysacd/__init__.py"]))
        self.assertTrue(ci_changes.requires_code_ci(["docs/ci.md", "Makefile"]))
        self.assertTrue(ci_changes.requires_code_ci(["pyproject.toml"]))
        self.assertTrue(ci_changes.requires_code_ci([".forgejo/workflows/ci.yml"]))
        self.assertTrue(ci_changes.requires_code_ci([".github/workflows/ci.yml"]))
        self.assertTrue(ci_changes.requires_code_ci(["tools/ci_changes.py"]))
        self.assertTrue(ci_changes.requires_code_ci(["tests/test_ci_changes.py"]))
        self.assertTrue(ci_changes.requires_code_ci(["src/pysacd/README.md"]))

    def test_empty_or_suspicious_paths_fail_closed(self):
        self.assertTrue(ci_changes.requires_code_ci([]))
        self.assertTrue(ci_changes.requires_code_ci([""]))
        self.assertTrue(ci_changes.requires_code_ci(["/docs/ci.md"]))
        self.assertTrue(ci_changes.requires_code_ci(["docs/../src/pysacd/__init__.py"]))

    def test_zero_sha_fails_closed(self):
        self.assertIsNone(ci_changes.git_changed_files(ci_changes.ZERO_SHA, "HEAD"))
        self.assertIsNone(ci_changes.git_changed_files("", "HEAD"))

    def test_rename_of_code_into_docs_requires_code_ci(self):
        with tempfile.TemporaryDirectory() as tmp:
            def git(*a):
                return subprocess.run(
                    ["git", "-c", "user.name=t", "-c", "user.email=t@example.invalid", *a],
                    cwd=tmp, check=True, capture_output=True, text=True,
                ).stdout.strip()

            git("init", "-q")
            Path(tmp, "csrc").mkdir()
            Path(tmp, "docs").mkdir()
            Path(tmp, "csrc", "a.c").write_text("int a(void){return 1;}\n" * 20)
            git("add", "-A")
            git("commit", "-qm", "base")
            base = git("rev-parse", "HEAD")
            git("mv", "csrc/a.c", "docs/a.md")
            git("commit", "-qm", "rename")
            head = git("rev-parse", "HEAD")
            cwd = os.getcwd()
            os.chdir(tmp)
            try:
                paths = ci_changes.git_changed_files(base, head)
            finally:
                os.chdir(cwd)
            self.assertEqual(sorted(paths), ["csrc/a.c", "docs/a.md"])
            self.assertTrue(ci_changes.requires_code_ci(paths))


if __name__ == "__main__":
    unittest.main()
