"""The Rust port of the SACD Ripper client and simulator (rust/pysacd-remote) against remote.py.

The Rust client copies a disc from the Python simulator, and the Python client reads from the
Rust simulator (ps3sim). Needs `cargo` (CI has the pinned toolchain; without it these tests skip
on a developer machine). The golden transcripts that pin the Rust client's requests to the Python
client's are checked by test_golden_transcripts_are_current and replayed by `cargo test`.
"""

import json
import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, os.path.dirname(__file__))
from test_remote import TOTAL, S, _image

from pysacd.remote import MAX_BLOCK, REQ_READ, RESP_READ, PS3Client, PS3Simulator, RemoteDisc

ROOT = Path(__file__).resolve().parent.parent
CRATE = ROOT / "rust" / "pysacd-remote"
_bin: Path | None = None
_tmp: str | None = None


def setUpModule():
    global _bin, _tmp
    cargo = shutil.which("cargo")
    if not cargo:
        return
    _tmp = tempfile.mkdtemp()
    env = {k: v for k, v in os.environ.items() if k not in ("LD_PRELOAD", "CARGO_TARGET_DIR")}
    subprocess.run([cargo, "build", "--locked", "--quiet", "--manifest-path", str(CRATE / "Cargo.toml"),
                    "--target-dir", os.path.join(_tmp, "target")], check=True, env=env)
    _bin = Path(_tmp) / "target" / "debug"


def tearDownModule():
    if _tmp:
        shutil.rmtree(_tmp, ignore_errors=True)


@unittest.skipUnless(shutil.which("cargo"), "needs cargo")
class RustAgainstPython(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.tmp = tempfile.mkdtemp()
        cls.iso = os.path.join(cls.tmp, "disc.iso")
        cls.data = _image()
        with open(cls.iso, "wb") as f:
            f.write(cls.data)

    @classmethod
    def tearDownClass(cls):
        shutil.rmtree(cls.tmp)

    def test_rust_client_copies_from_python_simulator(self):
        assert _bin is not None
        with PS3Simulator(self.iso, "127.0.0.1", 0) as s:
            out = os.path.join(self.tmp, "copy.iso")
            r = subprocess.run([str(_bin / "pysacd-remote"), "fetch", "{}:{}".format(*s.address), out, "--json"],
                               capture_output=True, text=True, timeout=120, check=True)
            self.assertEqual(subprocess.run([str(_bin / "pysacd-remote"), "size", "{}:{}".format(*s.address)],
                                            capture_output=True, text=True, timeout=60, check=True).stdout.strip(),
                             str(TOTAL))
        with open(out, "rb") as f:
            self.assertEqual(f.read(), self.data)
        steps = [json.loads(line) for line in r.stdout.splitlines()]
        self.assertEqual(steps[-1], {"stage": "done", "done": TOTAL, "total": TOTAL})
        self.assertTrue(all(set(x) == {"stage", "done", "total"} for x in steps))

    def test_rust_client_ranges_leave_holes(self):
        assert _bin is not None
        with PS3Simulator(self.iso, "127.0.0.1", 0) as s:
            out = os.path.join(self.tmp, "ranges.iso")
            subprocess.run([str(_bin / "pysacd-remote"), "fetch", "{}:{}".format(*s.address), out,
                            "--range", "0:600", "--range", "1001:2600"], capture_output=True, timeout=120, check=True)
        with open(out, "rb") as f:
            got = f.read()
        self.assertEqual(got[:600 * S], self.data[:600 * S])
        self.assertEqual(got[600 * S:1001 * S], bytes(401 * S))
        self.assertEqual(got[1001 * S:], self.data[1001 * S:])

    def test_rust_client_reports_a_failure_as_json(self):
        assert _bin is not None
        with PS3Simulator(self.iso, "127.0.0.1", 0, no_disc=True) as s:
            r = subprocess.run([str(_bin / "pysacd-remote"), "fetch", "{}:{}".format(*s.address),
                                os.path.join(self.tmp, "none.iso"), "--json"],
                               capture_output=True, text=True, timeout=60, check=False)
        self.assertEqual(r.returncode, 1)
        last = json.loads(r.stdout.splitlines()[-1])
        self.assertEqual((last["stage"], last["kind"]), ("error", "server"))
        self.assertFalse(os.path.exists(os.path.join(self.tmp, "none.iso")))

    def test_python_client_against_rust_simulator(self):
        assert _bin is not None
        p = subprocess.Popen([str(_bin / "ps3sim"), self.iso, "--listen", "127.0.0.1:0", "--area", "600:1000"],
                             stdout=subprocess.PIPE, text=True)
        try:
            assert p.stdout is not None
            line = p.stdout.readline()
            host, _, port = line.split()[1].rpartition(":")
            disc = RemoteDisc(host, int(port))
            self.assertEqual(disc.sectors, TOTAL)
            disc.seek(0)
            self.assertEqual(disc.read(), self.data)
            disc.close()
            c = PS3Client(host, int(port))
            c.open()

            def raw(lsn, n):
                return c._call(REQ_READ, lsn, n, want=RESP_READ)[2]
            self.assertEqual(raw(0, 2000), MAX_BLOCK)
            self.assertEqual(raw(590, 100), 10)
            self.assertEqual(raw(600, 1000), 401)
            self.assertEqual(raw(990, 100), 11)
            c.close()
        finally:
            p.kill()
            p.wait()
            if p.stdout:
                p.stdout.close()


class GoldenTranscripts(unittest.TestCase):
    def test_golden_transcripts_are_current(self):
        # The recorded bytes of the Python client: if remote.py changes what it sends, the Rust
        # client must follow, so the files are regenerated on purpose (tools/remote_golden.py).
        r = subprocess.run([sys.executable, "-I", str(ROOT / "tools" / "remote_golden.py"), "--check"],
                           capture_output=True, text=True, timeout=300, check=False, env={**os.environ, "PYTHONPATH": ""})
        self.assertEqual(r.returncode, 0, r.stderr[-2000:])


if __name__ == "__main__":
    unittest.main()
