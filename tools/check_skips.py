#!/usr/bin/env python3
"""Fail when a CI job's skipped tests aren't exactly the ones expected (#131).

    python3 -I tools/check_skips.py --job NAME REPORT.json

The engine check of tests/test_dst_full.py once looked for a function the engine stopped
exporting, and 44 tests, the comparison with sacd_extract among them, skipped for days in a green
job. So every skip a CI job may have is listed in tests/expected-skips.json, with its job, its
reason as pytest reports it, and why it's legitimate there. This fails on a new skip, on a skip
that has stopped (remove it from the list), on a changed reason, and on a report with no tests.
An entry with "optional": true is for a test that runs or skips depending on the runner's
hardware (CET shadow stacks): it may skip, with that reason, or run. A test may have several
optional entries for one job, when the job runs in more than one place (the lab's container and
GitHub's runner build the TSan engine with different compilers): it may then skip with any of
their reasons.
pytest writes the report when PYSACD_TEST_REPORT names a file (tests/conftest.py).
"""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

EXPECTED = Path(__file__).resolve().parents[1] / "tests" / "expected-skips.json"


def read_report(path: str | Path) -> tuple[int, dict[str, str]]:
    """(number of tests, {test: skip reason}) of the report tests/conftest.py wrote."""
    report = json.loads(Path(path).read_text(encoding="utf-8"))
    return report["tests"], report["skips"]


def expected_for(job: str, expected: list[dict]) -> dict[str, str]:
    """{test: reason} of the required entries that apply to a job."""
    return {t: e["reason"] for e in expected if job in e["jobs"] and not e.get("optional") for t in e["tests"]}


def optional_for(job: str, expected: list[dict]) -> dict[str, list[str]]:
    """{test: reasons} of the optional entries that apply to a job, in the order of the list."""
    out: dict[str, list[str]] = {}
    for e in expected:
        if job in e["jobs"] and e.get("optional"):
            for t in e["tests"]:
                out.setdefault(t, []).append(e["reason"])
    return out


def problems(tests: int, skips: dict[str, str], want: dict[str, str],
             may: dict[str, list[str]] | None = None) -> list[str]:
    """want: skips that must happen; may: skips that may happen (optional entries), each with the
    reasons it may have."""
    may = may or {}
    out = []
    if not tests:
        out.append("the report holds no tests")
    out += [f"unexpected skip: {t}: {skips[t]}" for t in sorted(skips.keys() - want.keys() - may.keys())]
    out += [f"no longer skips (remove it from {EXPECTED.name}): {t}" for t in sorted(want.keys() - skips.keys())]
    allowed = {**may, **{t: [r] for t, r in want.items()}}
    out += [f"skip reason changed: {t}: expected {' or '.join(map(repr, allowed[t]))}, got {skips[t]!r}"
            for t in sorted(skips.keys() & allowed.keys()) if skips[t] not in allowed[t]]
    return out


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--job", required=True)
    ap.add_argument("report")
    args = ap.parse_args(argv)
    expected = json.loads(EXPECTED.read_text(encoding="utf-8"))
    if not any(args.job in e["jobs"] for e in expected):
        print(f"unknown job {args.job!r}: not in {EXPECTED.name}", file=sys.stderr)
        return 2
    tests, skips = read_report(args.report)
    bad = problems(tests, skips, expected_for(args.job, expected), optional_for(args.job, expected))
    for line in bad:
        print(f"::error::{line}")
    print(f"{args.job}: {tests} tests, {len(skips)} skipped, {len(bad)} problem(s)")
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())
