"""PATH order on Windows CI: the C compiler's directory comes before the pinned Rust's.

Windows finds a program's DLLs on PATH, and gcc's own programs (cc1, as) load the first
libwinpthread-1.dll they find. The pinned Rust's bin directory carries an older copy, which makes
gcc fail without a message, so the workflows add Rust to PATH first and the compiler second
($GITHUB_PATH entries go to the front, later ones first). Nothing else works around it.
"""

import os
import shutil
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
WORKFLOWS = ROOT / ".github" / "workflows"


def norm(d):
    # resolved, so a temporary directory under a symlink (macOS /var) or a short name (Windows RUNNER~1)
    # compares equal to the compiler's resolved directory
    return os.path.normcase(os.path.normpath(str(Path(d).resolve())))


def misordered(path, cc):
    """The directories before the compiler's on `path` that hold a libwinpthread DLL (none: fine)."""
    dirs = [norm(d) for d in path.split(os.pathsep) if d]
    cc_dir = norm(Path(cc).parent)
    if cc_dir not in dirs:
        return []
    return [d for d in dirs[:dirs.index(cc_dir)] if (Path(d) / "libwinpthread-1.dll").is_file()]


class PathOrder(unittest.TestCase):
    def test_checker_flags_a_dll_directory_ahead_of_the_compiler(self):
        with tempfile.TemporaryDirectory() as tmp:
            rust, mingw = Path(tmp, "rust"), Path(tmp, "mingw")
            for d in (rust, mingw):
                d.mkdir()
                (d / "libwinpthread-1.dll").touch()
            (mingw / "gcc").touch()
            self.assertEqual(misordered(os.pathsep.join([str(rust), str(mingw)]), mingw / "gcc"), [norm(rust)])
            self.assertEqual(misordered(os.pathsep.join([str(mingw), str(rust)]), mingw / "gcc"), [])

    @unittest.skipUnless(sys.platform == "win32", "the DLL search is Windows'")
    def test_compiler_is_ahead_of_any_other_libwinpthread(self):
        # gcc first: the workflows put MSYS2's gcc.exe ahead; a bare `cc` may be another toolchain's, further down PATH
        cc = shutil.which(os.environ.get("CC") or "gcc") or shutil.which("cc")
        if not cc:
            self.skipTest("no C compiler on PATH")
        self.assertEqual(misordered(os.environ["PATH"], cc), [])

    def test_workflows_add_rust_before_the_compiler(self):
        for name, compiler in (("portability.yml", "- name: Put the MinGW toolchain on PATH, ahead of Rust"),
                               ("workflow.yml", "- uses: msys2/setup-msys2")):
            with self.subTest(workflow=name):
                text = (WORKFLOWS / name).read_text(encoding="utf-8")
                rust = "- name: Rust, pinned in dsd2pcm.lock"
                self.assertIn(rust, text)
                self.assertIn(compiler, text)
                self.assertLess(text.index(rust), text.index(compiler),
                                f"{name}: the Rust step must come before the compiler's, so the compiler is first on PATH")


if __name__ == "__main__":
    unittest.main()
