"""Tests for tools/shard_tests.py: deterministic LPT sharding and report merge."""

import json
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "tools"))

import shard_tests


class ShardTests(unittest.TestCase):
    def test_every_file_lands_in_exactly_one_shard(self):
        files = sorted((ROOT / "tests").glob("test_*.py"))
        for total in (1, 2, 3, 5):
            seen: list[Path] = []
            for k in range(1, total + 1):
                part = shard_tests.shard_files(files, k, total)
                self.assertTrue(part)
                seen.extend(part)
            self.assertEqual(sorted(seen), files)
            self.assertEqual(len(seen), len(set(seen)))

    def test_largest_files_are_spread_across_shards(self):
        with tempfile.TemporaryDirectory() as d:
            tmp = Path(d)
            sizes = [1000, 900, 800, 100, 100, 100]
            files = []
            for i, size in enumerate(sizes):
                p = tmp / f"test_{i}.py"
                p.write_bytes(b"x" * size)
                files.append(p)
            s1 = shard_tests.shard_files(files, 1, 3)
            s2 = shard_tests.shard_files(files, 2, 3)
            s3 = shard_tests.shard_files(files, 3, 3)
            self.assertIn(tmp / "test_0.py", s1)
            self.assertIn(tmp / "test_1.py", s2)
            self.assertIn(tmp / "test_2.py", s3)

    def test_invalid_shard_bounds_raise(self):
        files = sorted((ROOT / "tests").glob("test_*.py"))
        with self.assertRaises(ValueError):
            shard_tests.shard_files(files, 0, 2)
        with self.assertRaises(ValueError):
            shard_tests.shard_files(files, 3, 2)
        with self.assertRaises(ValueError):
            shard_tests.shard_files(files, 1, 0)

    def test_merge_reports_combines_counts_and_skips(self):
        with tempfile.TemporaryDirectory() as d:
            p1 = Path(d, "r1.json")
            p2 = Path(d, "r2.json")
            p1.write_text(json.dumps({"tests": 10, "skips": {"tests.a": "r1"}}), encoding="utf-8")
            p2.write_text(json.dumps({"tests": 15, "skips": {"tests.b": "r2"}}), encoding="utf-8")
            merged = shard_tests.merge_reports([p1, p2])
            self.assertEqual(merged, {"tests": 25, "skips": {"tests.a": "r1", "tests.b": "r2"}})

    def test_merge_reports_rejects_conflicting_skip_reason(self):
        with tempfile.TemporaryDirectory() as d:
            p1 = Path(d, "r1.json")
            p2 = Path(d, "r2.json")
            p1.write_text(json.dumps({"tests": 1, "skips": {"tests.a": "r1"}}), encoding="utf-8")
            p2.write_text(json.dumps({"tests": 1, "skips": {"tests.a": "r2"}}), encoding="utf-8")
            with self.assertRaises(ValueError):
                shard_tests.merge_reports([p1, p2])


if __name__ == "__main__":
    unittest.main()
