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

    def test_non_regular_modes_fail_closed(self):
        sha = "1" * 40
        ok = f":100644 100644 {sha} {sha} M\0docs/ci.md\0"
        self.assertEqual(ci_changes.parse_raw(ok), ["docs/ci.md"])
        added = f":000000 100644 {sha} {sha} A\0docs/new.md\0"
        self.assertEqual(ci_changes.parse_raw(added), ["docs/new.md"])
        link = f":000000 120000 {sha} {sha} A\0docs/link.md\0"
        self.assertIsNone(ci_changes.parse_raw(link))
        typechg = f":100644 120000 {sha} {sha} T\0README.md\0"
        self.assertIsNone(ci_changes.parse_raw(typechg))
        removed_link = f":120000 000000 {sha} {sha} D\0docs/link.md\0"
        self.assertIsNone(ci_changes.parse_raw(removed_link))
        self.assertIsNone(ci_changes.parse_raw(f":160000 160000 {sha} {sha} M\0docs/sub\0"))
        self.assertIsNone(ci_changes.parse_raw("garbage\0"))

    def test_symlink_in_real_diff_requires_code_ci(self):
        import os
        import subprocess
        import tempfile

        with tempfile.TemporaryDirectory() as d:
            def git(*a):
                return subprocess.run(["git", "-C", d, *a], check=True, capture_output=True, text=True).stdout.strip()

            git("init", "-q")
            git("config", "user.email", "t@example.invalid")
            git("config", "user.name", "t")
            Path(d, "a.txt").write_text("x\n")
            git("add", ".")
            git("commit", "-q", "-m", "base")
            base = git("rev-parse", "HEAD")
            (Path(d) / "docs").mkdir()
            os.symlink("/etc/passwd", Path(d, "docs", "x.md"))
            git("add", ".")
            git("commit", "-q", "-m", "link")
            head = git("rev-parse", "HEAD")
            cwd = os.getcwd()
            os.chdir(d)
            try:
                self.assertIsNone(ci_changes.git_changed_files(base, head))
            finally:
                os.chdir(cwd)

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
