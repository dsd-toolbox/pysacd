"""tools/check_skips.py: a skip nobody expected fails CI (#131)."""

import json
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "tools"))

import check_skips

REPORT = {"tests": 2, "skips": {"tests.t.A.off": "set X"}}


class CheckSkips(unittest.TestCase):
    def report(self, report: dict = REPORT) -> tuple[int, dict[str, str]]:
        with tempfile.TemporaryDirectory() as d:
            p = Path(d, "r.json")
            p.write_text(json.dumps(report))
            return check_skips.read_report(p)

    def test_reads_tests_and_skips(self):
        self.assertEqual(self.report(), (2, {"tests.t.A.off": "set X"}))

    def test_exactly_the_expected_skips_pass(self):
        self.assertEqual(check_skips.problems(*self.report(), {"tests.t.A.off": "set X"}), [])

    def test_a_new_skip_fails(self):
        self.assertIn("unexpected skip", check_skips.problems(*self.report(), {})[0])

    def test_a_stopped_skip_fails(self):
        want = {"tests.t.A.off": "set X", "tests.t.A.gone": "set Y"}
        self.assertIn("no longer skips", check_skips.problems(*self.report(), want)[0])

    def test_a_changed_reason_fails(self):
        self.assertIn("reason changed", check_skips.problems(*self.report(), {"tests.t.A.off": "set Z"})[0])

    def test_an_optional_skip_may_happen_or_not(self):
        may = {"tests.t.A.off": ["set X"], "tests.t.A.hw": ["no hardware"]}
        self.assertEqual(check_skips.problems(*self.report(), {}, may), [])
        self.assertIn("reason changed", check_skips.problems(*self.report(), {}, {"tests.t.A.off": ["set Z"]})[0])
        entries = [{"jobs": ["j"], "reason": "r", "tests": ["a"], "optional": True},
                   {"jobs": ["j"], "reason": "s", "tests": ["b"]}]
        self.assertEqual(check_skips.expected_for("j", entries), {"b": "s"})
        self.assertEqual(check_skips.optional_for("j", entries), {"a": ["r"]})

    def test_an_optional_skip_may_have_one_reason_per_entry(self):
        entries = [{"jobs": ["j"], "reason": "set X", "tests": ["tests.t.A.off"], "optional": True},
                   {"jobs": ["j", "k"], "reason": "set Y", "tests": ["tests.t.A.off"], "optional": True},
                   {"jobs": ["k"], "reason": "set X", "tests": ["tests.t.A.off"]}]
        may = check_skips.optional_for("j", entries)
        self.assertEqual(may, {"tests.t.A.off": ["set X", "set Y"]})
        self.assertEqual(check_skips.problems(*self.report(), {}, may), [])
        self.assertEqual(check_skips.problems(2, {"tests.t.A.off": "set Y"}, {}, may), [])
        self.assertEqual(check_skips.problems(2, {}, {}, may), [])
        bad = check_skips.problems(2, {"tests.t.A.off": "set Z"}, {}, may)
        self.assertEqual(bad, ["skip reason changed: tests.t.A.off: expected 'set X' or 'set Y', got 'set Z'"])
        # a required entry is not widened by another job's optional one
        self.assertEqual(check_skips.optional_for("k", entries), {"tests.t.A.off": ["set Y"]})
        self.assertIn("reason changed", check_skips.problems(2, {"tests.t.A.off": "set Y"},
                                                             check_skips.expected_for("k", entries),
                                                             check_skips.optional_for("k", entries))[0])

    def test_the_tsan_job_allows_both_shadow_stack_skips(self):
        """The lab's TSan engine has no SHSTK mark; GitHub's has one and may lack the hardware."""
        expected = json.loads(check_skips.EXPECTED.read_text(encoding="utf-8"))
        t = "tests.test_pcm_dsd2pcm.ShadowStacks.test_golden_with_shadow_stacks_on"
        self.assertNotIn(t, check_skips.expected_for("tsan", expected))
        self.assertEqual(sorted(check_skips.optional_for("tsan", expected)[t]), [
            "the engine has no SHSTK mark: a HARDEN=0 sanitizer build (no -fcf-protection)",
            "user-space shadow stacks not available here (CPU, kernel or glibc)"])
        self.assertEqual(check_skips.expected_for("asan", expected)[t],
                         "the engine has no SHSTK mark: a HARDEN=0 sanitizer build (no -fcf-protection)")

    def test_no_tests_fails(self):
        self.assertIn("no tests", check_skips.problems(*self.report({"tests": 0, "skips": {}}), {})[0])

    def test_every_expected_skip_says_why(self):
        for e in json.loads(check_skips.EXPECTED.read_text(encoding="utf-8")):
            self.assertTrue(e["why"].strip() and e["reason"].strip() and e["jobs"] and e["tests"], e)


if __name__ == "__main__":
    unittest.main()
