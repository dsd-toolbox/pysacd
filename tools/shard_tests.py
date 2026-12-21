#!/usr/bin/env python3
"""Deterministically shard pytest test files and merge PYSACD_TEST_REPORT JSONs.

    python3 -I tools/shard_tests.py list --shard K --total N [--dir tests]
    python3 -I tools/shard_tests.py merge --out report.json report-1.json report-2.json ...

Sharding uses largest-first greedy bin packing by file size (a simple LPT
heuristic) so large test modules are spread across shards without adding any
third-party dependency to the hash-locked requirements files. Every matching
``test_*.py`` file lands in exactly one shard.
"""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path


def shard_files(files: list[Path], shard: int, total: int) -> list[Path]:
    """Return the sorted list of files assigned to 1-indexed ``shard`` of ``total``."""
    if total < 1:
        raise ValueError(f"total must be >= 1, got {total}")
    if not (1 <= shard <= total):
        raise ValueError(f"shard must be in 1..{total}, got {shard}")

    ordered = sorted(files, key=lambda p: (-p.stat().st_size, p.as_posix()))
    loads = [0] * total
    buckets: list[list[Path]] = [[] for _ in range(total)]

    for path in ordered:
        idx = min(range(total), key=lambda i: (loads[i], i))
        buckets[idx].append(path)
        loads[idx] += path.stat().st_size

    return sorted(buckets[shard - 1], key=lambda p: p.as_posix())


def merge_reports(paths: list[Path]) -> dict[str, object]:
    """Merge per-shard ``PYSACD_TEST_REPORT`` JSON files into one report."""
    if not paths:
        raise ValueError("no report files supplied")
    total_tests = 0
    skips: dict[str, str] = {}
    for path in paths:
        data = json.loads(path.read_text(encoding="utf-8"))
        total_tests += int(data["tests"])
        for test_name, reason in data["skips"].items():
            if test_name in skips and skips[test_name] != reason:
                raise ValueError(
                    f"conflicting skip reasons for {test_name}: {skips[test_name]!r} vs {reason!r}"
                )
            skips[test_name] = reason
    return {"tests": total_tests, "skips": dict(sorted(skips.items()))}


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    sub = ap.add_subparsers(dest="cmd", required=True)

    p_list = sub.add_parser("list", help="Print test files for one shard (one per line)")
    p_list.add_argument("--shard", type=int, required=True, help="1-indexed shard number")
    p_list.add_argument("--total", type=int, required=True, help="Total number of shards")
    p_list.add_argument("--dir", type=Path, default=Path("tests"), help="Directory containing test_*.py")

    p_merge = sub.add_parser("merge", help="Merge shard JSON test reports")
    p_merge.add_argument("--out", type=Path, required=True, help="Output JSON report path")
    p_merge.add_argument("reports", nargs="+", type=Path, help="Input shard report JSON files")

    args = ap.parse_args(argv)
    if args.cmd == "list":
        files = sorted(args.dir.glob("test_*.py"))
        chosen = shard_files(files, args.shard, args.total)
        for p in chosen:
            print(p.as_posix())
        return 0

    merged = merge_reports(args.reports)
    args.out.write_text(json.dumps(merged, indent=1), encoding="utf-8")
    return 0


if __name__ == "__main__":
    sys.exit(main())
