"""The Makefile quotes $(PYTHON): setup.py passes an absolute path, which may contain a space."""

import os
import re
import shutil
import subprocess
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
SPACED = "/opt/Program Files/python3"


class MakefilePythonQuote(unittest.TestCase):
    def test_every_use_is_quoted(self):
        for n, line in enumerate((ROOT / "Makefile").read_text().splitlines(), 1):
            if line.lstrip().startswith("#") or "PYTHON ?=" in line:
                continue
            for m in re.finditer(r"\$\(PYTHON\)", line):
                self.assertTrue(
                    line[: m.start()].endswith('"') and line[m.end():].startswith('"'),
                    f"Makefile:{n}: $(PYTHON) is not quoted: {line.strip()}",
                )

    @unittest.skipUnless(shutil.which("make"), "make")
    def test_dry_run_keeps_a_spaced_path_whole(self):
        # -B: rebuild the fetch rules even when their outputs exist; -n: print, run nothing.
        # The fetch rules exist only when the Makefile fetches the libraries itself: a job that
        # sets SCARLETBOOK_DIR or DSD2PCM_DIR (the TSan job's own builds) must not hide them here.
        env = {k: v for k, v in os.environ.items() if k not in ("SCARLETBOOK_DIR", "DSD2PCM_DIR")}
        for target in ("build/scarletbook/.pysacd-scarletbook", "build/dsd2pcm/.pysacd-dsd2pcm"):
            out = subprocess.run(
                ["make", "-n", "-B", f"PYTHON={SPACED}", target],
                cwd=ROOT, env=env, capture_output=True, text=True, check=False,
            )
            self.assertIn(f'"{SPACED}" tools/', out.stdout, out.stdout + out.stderr)


if __name__ == "__main__":
    unittest.main()
