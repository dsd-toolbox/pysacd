"""Salvage mode (--salvage, #224): damaged images converted with an exact gap report.

Each test damages a generated disc in a known place and checks the report (first frame, length,
reason), the exit status (3: converted, with damage) and that everything outside the gaps is
byte-identical to a conversion of the undamaged disc. Without --salvage nothing changes: the
same images are refused or end with exit status 1 as before.
"""

from __future__ import annotations

import os
import subprocess
import sys
import unittest
from pathlib import Path
from unittest import mock

sys.path.insert(0, os.path.dirname(__file__))
import fsutil
import sacdgen

from pysacd import _native
from pysacd._native import Gap
from pysacd.toc import SACDImage

SRC = Path(__file__).resolve().parents[1] / "src"
S = 2048
FRAME = 2 * 4704            # one stereo frame
SILENCE = b"\x69" * FRAME   # what the engine writes for a frame the image lacks
TRACKS = [100, 100, 900]
FRAMES = sum(TRACKS)
# The damage: the sectors from the one where frame LOST[0] starts up to the one where frame
# LOST[1] starts. The frame before LOST[0] ends in the first of them, so it goes too.
LOST = (130, 150)
MID = Gap(LOST[0] - 1, LOST[1] - LOST[0] + 1, "missing")


def _native_ok() -> bool:
    try:
        _native._load()
        return True
    except (ImportError, OSError, RuntimeError):
        return False


def _frame(k: int) -> bytes:
    """A plain DSD frame that no other frame equals, and that is not silence."""
    return (k.to_bytes(2, "big") + b"\x5a\xc3") * (FRAME // 4)


class Disc:
    """A stereo plain-DSD disc of three tracks, and where its frames lie."""

    def __init__(self) -> None:
        frames = [_frame(k) for k in range(FRAMES)]
        img, (lay,) = sacdgen.build_image([sacdgen.AreaSpec(2, frames, TRACKS, dst=False, titles=["One", "Two", "Three"])],
                                          sacdgen.DiscInfo(title="Salvage", artist="pysacd"))
        _, first = sacdgen.mux(frames, False)
        self.image = bytes(img)
        self.lay = lay
        self.first = first      # per frame: the audio sector (from the area's first) where it starts

    def lsn(self, frame: int) -> int:
        return self.lay.audio_start + self.first[frame]

    def zeroed(self, lo: int, hi: int | None) -> bytes:
        """The image with the sectors from frame lo's first up to frame hi's first (None: to the
        end of the area's audio) reading as zeros."""
        a, b = self.lsn(lo), self.lay.audio_end + 1 if hi is None else self.lsn(hi)
        return self.image[:a * S] + bytes((b - a) * S) + self.image[b * S:]


@unittest.skipUnless(_native_ok(), "native engine not built")
class Library(unittest.TestCase):
    """run_area(salvage=True) and RunInfo.gaps."""

    @classmethod
    def setUpClass(cls):
        cls.disc = Disc()

    def setUp(self):
        self.tmp = fsutil.TempDir(prefix="pysacd-sg")
        self.dir = Path(self.tmp.name)

    def tearDown(self):
        self.tmp.cleanup()

    def run_area(self, image: bytes, lo: int = 0, hi: int = FRAMES, **kw) -> tuple[_native.RunInfo, bytes]:
        """Frames lo..hi as headerless DSDIFF: the frames' bytes, one after the other."""
        iso = self.dir / "in.iso"
        iso.write_bytes(image)
        out = self.dir / "out.dff"
        out.unlink(missing_ok=True)     # a test may run the area twice
        with SACDImage(str(iso)) as img:
            disc = img.read_toc()
            run = _native.run_area(img, str(iso), disc.stereo, [_native.OutputSpec("dff", out, lo, hi)],
                                   threads=2, exact=True, **kw)
        data = out.read_bytes()
        self.assertEqual(len(data), (hi - lo) * FRAME)
        return run, data

    def check_mid(self, run: _native.RunInfo, data: bytes) -> None:
        """Exactly the frames of MID are silence; every other frame is the disc's own."""
        self.assertEqual(run.gaps, [MID])
        self.assertEqual(run.gaps_total, 1)
        for k in range(FRAMES):
            want = SILENCE if MID.first <= k < MID.first + MID.count else _frame(k)
            self.assertEqual(data[k * FRAME:(k + 1) * FRAME], want, f"frame {k}")

    def test_undamaged_has_no_gaps_and_the_same_bytes(self):
        plain, a = self.run_area(self.disc.image)
        salvaged, b = self.run_area(self.disc.image, salvage=True)
        self.assertEqual(a, b"".join(_frame(k) for k in range(FRAMES)))
        self.assertEqual(a, b)
        for run in (plain, salvaged):
            self.assertEqual((run.gaps, run.gaps_total, run.unreadable_sectors), ([], 0, 0))

    def test_zeroed_sectors_are_one_gap_of_silence(self):
        run, data = self.run_area(self.disc.zeroed(*LOST), salvage=True)
        self.check_mid(run, data)
        self.assertEqual(run.unreadable_sectors, 0)
        self.assertEqual(str(MID), "00:01:54-00:01:74 (frame 129, 21 frames, 0.28 s): missing")

    def test_every_run_reports_its_gaps(self):
        # without salvage too: the report is not what the option adds
        run, data = self.run_area(self.disc.zeroed(*LOST))
        self.check_mid(run, data)

    def test_two_gaps_in_frame_order(self):
        img = Disc.zeroed(self.disc, 400, 410)
        img = img[:self.disc.lsn(LOST[0]) * S] + self.disc.zeroed(*LOST)[self.disc.lsn(LOST[0]) * S:self.disc.lsn(LOST[1]) * S] \
            + img[self.disc.lsn(LOST[1]) * S:]
        run, _ = self.run_area(img, salvage=True)
        self.assertEqual(run.gaps, [MID, Gap(399, 11, "missing")])

    def test_only_gaps_in_the_outputs_ranges_are_reported(self):
        run, data = self.run_area(self.disc.zeroed(*LOST), lo=200, hi=300, salvage=True)
        self.assertEqual(run.gaps, [])
        self.assertEqual(data, b"".join(_frame(k) for k in range(200, 300)))
        run, _ = self.run_area(self.disc.zeroed(*LOST), lo=140, hi=300, salvage=True)
        self.assertEqual(run.gaps, [Gap(140, 10, "missing")])

    def test_a_lost_tail_is_refused_without_salvage_and_one_gap_with_it(self):
        # track 3 alone, 10 of its 900 frames left: mostly silence
        img = self.disc.zeroed(210, None)
        with self.assertRaisesRegex(_native.NativeError, "lacks most of the audio"):
            self.run_area(img, lo=200, hi=FRAMES)
        run, data = self.run_area(img, lo=200, hi=FRAMES, salvage=True)
        self.assertEqual(run.gaps, [Gap(209, FRAMES - 209, "missing")])
        self.assertEqual(data[:9 * FRAME], b"".join(_frame(k) for k in range(200, 209)))
        self.assertEqual(data[9 * FRAME:], SILENCE * (FRAMES - 209))

    def unreadable(self, read):
        """`read` as a sector source that cannot read the sectors of LOST."""
        a, b = self.disc.lsn(LOST[0]), self.disc.lsn(LOST[1])
        self.calls = 0

        def source(lsn: int, count: int) -> bytes:
            self.calls += 1
            if lsn < b and lsn + count > a:
                raise OSError(5, "Input/output error")
            return read(lsn, count)
        return source

    def from_image(self, lsn: int, count: int) -> bytes:
        return self.disc.image[lsn * S:(lsn + count) * S]

    def test_unreadable_sectors_of_a_source_end_the_run_without_salvage(self):
        with self.assertRaises(_native.NativeError), self.assertLogs("pysacd.engine", "ERROR"):
            self.run_area(self.disc.image, source=self.unreadable(self.from_image))

    def test_unreadable_sectors_of_a_source_are_a_gap(self):
        bad = self.disc.lsn(LOST[1]) - self.disc.lsn(LOST[0])
        with self.assertLogs("pysacd.engine", "WARNING") as logs:
            run, data = self.run_area(self.disc.image, source=self.unreadable(self.from_image), salvage=True)
        self.check_mid(run, data)
        self.assertGreaterEqual(run.unreadable_sectors, bad)
        self.assertTrue(any("unreadable sector" in m for m in logs.output), logs.output)

    def test_unreadable_sectors_of_the_file_are_a_gap(self):
        # by path: salvage reads the file through its own sector source
        real = _native._file_source
        with mock.patch.object(_native, "_file_source", lambda f: self.unreadable(real(f))), \
                self.assertLogs("pysacd.engine", "WARNING"):
            run, data = self.run_area(self.disc.image, salvage=True)
        self.check_mid(run, data)
        self.assertGreater(run.unreadable_sectors, 0)

    def test_a_source_that_is_gone_costs_bounded_work(self):
        # every read from LOST on fails: the rest of the area is one gap, and the source is asked
        # at most about 50 times per run of failures in a block of 1024 sectors (1 + 32 + 6 probes + 10
        # halvings), not once per sector
        a = self.disc.lsn(LOST[0])
        calls = [0]

        def source(lsn: int, count: int) -> bytes:
            calls[0] += 1
            if lsn + count > a:
                raise OSError("gone")
            return self.from_image(lsn, count)
        with self.assertLogs("pysacd.engine", "WARNING"):
            run, data = self.run_area(self.disc.image, source=source, salvage=True)
        self.assertEqual(run.gaps, [Gap(MID.first, FRAMES - MID.first, "missing")])
        self.assertEqual(data[:MID.first * FRAME], b"".join(_frame(k) for k in range(MID.first)))
        sectors = self.disc.lay.audio_end + 1 - a
        self.assertLess(calls[0], 200 + 50 * (sectors // 1024 + 2))

    def test_frames_that_do_not_decode_are_a_gap_of_filler(self):
        frames = [sacdgen._dst_frame(2, k) for k in range(120)]
        for k in range(40, 45):
            frames[k] = b"\xff" + sacdgen._rng_bytes(1000 + k, 60)
        img, _ = sacdgen.build_image([sacdgen.AreaSpec(2, frames, [120], titles=["One"])],
                                     sacdgen.DiscInfo(title="filler"))
        with self.assertLogs("pysacd.engine", "WARNING"):
            run, data = self.run_area(bytes(img), hi=120, salvage=True)
        # Random bytes behind a "compressed" flag need not all fail to decode (one may decode to
        # noise): the report names exactly the frames among 40-44 written as filler, and every
        # frame outside 40-44 is the disc's own
        self.assertEqual(len(run.gaps), 1, run.gaps)
        (gap,) = run.gaps
        self.assertEqual(gap.reason, "undecodable")
        self.assertTrue(40 <= gap.first and gap.first + gap.count <= 45, gap)
        for k in range(120):
            if gap.first <= k < gap.first + gap.count:
                want = b"\x55" * FRAME
            elif 40 <= k < 45:
                continue
            else:
                want = sacdgen._dsd_frame(2, k)
            self.assertEqual(data[k * FRAME:(k + 1) * FRAME], want, f"frame {k}")

    def test_the_report_is_capped_and_counts_the_rest(self):
        with mock.patch.object(_native, "MAX_GAPS", 1):
            img = self.disc.zeroed(400, 410)
            img = img[:self.disc.lsn(LOST[0]) * S] + bytes((self.disc.lsn(LOST[1]) - self.disc.lsn(LOST[0])) * S) \
                + img[self.disc.lsn(LOST[1]) * S:]
            run, _ = self.run_area(img, salvage=True)
        self.assertEqual((run.gaps, run.gaps_total), ([MID], 2))


@unittest.skipUnless(_native_ok(), "native engine not built")
class Commands(unittest.TestCase):
    """pysacd-extract --salvage and pysacd convert --salvage."""

    @classmethod
    def setUpClass(cls):
        cls.disc = Disc()

    def setUp(self):
        self.tmp = fsutil.TempDir(prefix="pysacd-sg")
        self.dir = Path(self.tmp.name)
        self.n = 0

    def tearDown(self):
        self.tmp.cleanup()

    def run_py(self, image: bytes, *args: str) -> tuple[int, dict[str, bytes], str]:
        """Run a command on the image; `{out}` in args is a new output folder. Returns the exit
        status, the files left there by name, and stderr."""
        self.n += 1
        iso = self.dir / f"in{self.n}.iso"
        iso.write_bytes(image)
        out = self.dir / f"out{self.n}"
        out.mkdir()
        r = subprocess.run([sys.executable, *[str(out) if a == "{out}" else str(iso) if a == "{iso}" else a for a in args]],
                           env=dict(os.environ, PYTHONPATH=str(SRC)), cwd=out, capture_output=True, text=True,
                           check=False)
        root = fsutil.lp(out)
        files = {p.name: p.read_bytes() for p in root.rglob("*") if p.is_file()}
        iso.unlink()
        err = r.stderr
        if r.returncode not in (0, 3):      # what a failed run said on stdout helps to read the failure
            err += "\n-- stdout --\n" + r.stdout
        return r.returncode, files, err

    def extract(self, image: bytes, *flags: str):
        return self.run_py(image, "-m", "pysacd.extract", "--no-cfg", "-2", "-s", *flags, "-o", "{out}", "-i", "{iso}")

    def convert(self, image: bytes, *flags: str):
        return self.run_py(image, "-m", "pysacd", "convert", "--config", os.devnull, "--no-musicbrainz", "--no-cover",
                           "-o", "{out}", *flags, "{iso}")

    def test_extract_undamaged_is_unchanged(self):
        rc, plain, _ = self.extract(self.disc.image)
        self.assertEqual(rc, 0)
        self.assertEqual(len(plain), 3)
        rc, files, err = self.extract(self.disc.image, "--salvage")
        self.assertEqual(rc, 0, err)
        self.assertEqual(files, plain)
        self.assertNotIn("salvage", err)

    def test_extract_reports_the_gap_and_exits_3(self):
        _, plain, _ = self.extract(self.disc.image)
        damaged = self.disc.zeroed(*LOST)
        rc, default, err = self.extract(damaged)
        self.assertEqual(rc, 1, err)                # as before: complete, with warnings
        self.assertNotIn("salvage", err)
        rc, files, err = self.extract(damaged, "--salvage")
        self.assertEqual(rc, 3, err)
        self.assertEqual(files, default)            # the same files as without the option
        self.assertIn(f"salvage: Stereo area: gap at {MID}\n", err)
        self.assertIn("WARNING: salvage: the input is damaged: 1 gap in all", err)
        names = sorted(files)
        self.assertEqual(len(names), 3)
        # the tracks without damage are byte-identical to a normal conversion; the damaged one
        # has the same length
        self.assertEqual([files[n] == plain[n] for n in names], [True, False, True])
        self.assertEqual(len(files[names[1]]), len(plain[names[1]]))

    def test_extract_salvages_what_the_default_refuses(self):
        damaged = self.disc.zeroed(210, None)
        rc, files, err = self.extract(damaged, "-t", "3")
        self.assertEqual((rc, files), (255, {}), err)
        rc, files, err = self.extract(damaged, "-t", "3", "--salvage")
        self.assertEqual(rc, 3, err)
        self.assertEqual(len(files), 1)
        self.assertIn(f"gap at {Gap(209, FRAMES - 209, 'missing')}\n", err)

    def test_extract_from_a_file_cut_short(self):
        _, plain, _ = self.extract(self.disc.image)
        # cut inside track 2: the default refuses (more silence than audio), salvage writes all
        # three tracks, the first one whole
        cut = self.disc.image[:self.disc.lsn(150) * S]
        rc, files, err = self.extract(cut)
        self.assertEqual((rc, files), (255, {}), err)
        rc, files, err = self.extract(cut, "--salvage")
        self.assertEqual(rc, 3, err)
        self.assertEqual(sorted(files), sorted(plain))
        self.assertEqual(files[min(files)], plain[min(plain)])
        self.assertEqual({n: len(b) for n, b in files.items()}, {n: len(b) for n, b in plain.items()})
        self.assertIn(f"gap at {Gap(149, FRAMES - 149, 'missing')}\n", err)

    def test_extract_leaves_out_tracks_past_a_file_cut_far_short(self):
        # 20 frames of audio left: the image's sectors could hold tracks 1 and 2 at most (the
        # frame bound, which salvage does not lift), so track 3 is left out and said so
        cut = self.disc.image[:self.disc.lsn(20) * S]
        rc, files, err = self.extract(cut, "--salvage")
        self.assertEqual(rc, 3, err)
        self.assertEqual(len(files), 2)
        self.assertEqual(err.count("not written: its audio"), 1)
        self.assertIn(f"gap at {Gap(19, 181, 'missing')}\n", err)
        self.assertIn("WARNING: salvage: the input is damaged: 2 gaps in all", err)

    def test_convert_reports_the_gap_and_exits_3(self):
        rc, plain, err = self.convert(self.disc.image)
        self.assertEqual(rc, 0, err)
        rc, files, err = self.convert(self.disc.image, "--salvage")
        self.assertEqual((rc, files), (0, plain), err)
        self.assertNotIn("salvage", err)
        damaged = self.disc.zeroed(*LOST)
        rc, default, err = self.convert(damaged)
        self.assertEqual(rc, 0, err)                # as before: a warning per track only
        rc, files, err = self.convert(damaged, "--salvage")
        self.assertEqual(rc, 3, err)
        self.assertEqual(files, default)
        self.assertIn(f": salvage: gap at {MID}\n", err)
        self.assertIn("is damaged: 1 gap in all", err)
        names = sorted(files)
        self.assertEqual([files[n] == plain[n] for n in names], [True, False, True])

    def test_convert_salvages_what_the_default_refuses(self):
        damaged = self.disc.zeroed(210, None)
        rc, files, err = self.convert(damaged, "-t", "3")
        self.assertEqual((rc, files), (1, {}), err)
        rc, files, err = self.convert(damaged, "-t", "3", "--salvage")
        self.assertEqual(rc, 3, err)
        self.assertEqual(len(files), 1)
        cut = self.disc.image[:self.disc.lsn(20) * S]
        rc, files, err = self.convert(cut, "--salvage")
        self.assertEqual(rc, 3, err)
        self.assertEqual(len(files), 2)
        self.assertEqual(err.count("salvage: not written"), 1)

    def test_a_failure_beats_damage_in_the_exit_status(self):
        from pysacd.__main__ import _worse
        self.assertEqual([_worse(a, b) for a, b in ((0, 0), (0, 3), (3, 0), (3, 1), (1, 3), (1, 0), (3, 3))],
                         [0, 3, 3, 1, 1, 1, 3])


if __name__ == "__main__":
    unittest.main()
