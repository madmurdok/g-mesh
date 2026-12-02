"""Tests of go_rule.py, the GM-737 pre-registered go rule (docs/design/GM-737-cre-finetune.md
section 6, D5 a; section 8 item 14): one planted report JSON per clause flips the verdict.
Planted reports follow the shape of `debug-embed-eval report --json` (GM-736's stored
s6-report.json); the smoke test reads GM-736's stored CRE base int8 reports when present.
stdlib only (Python 3.11).

Run: python -m unittest discover -s eval/training/gm737 -p 'test_go_rule.py'
"""

import contextlib
import copy
import io
import json
import os
import sys
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import go_rule as G  # noqa: E402

ARM = "gm737-cre-full-int8sq-structured"
GM736 = (Path(os.environ.get("GMESH_DATA", "~/Projects/ClaudeProjects/.data/g-mesh/g-mesh-data")).expanduser()
         / "gm736" / "measure" / "coderankembed-int8sq-structured")


def gates(q1="+4.2", q2="+0.057", passed=(True, True, True, True, True)):
    details = [f"recall@10 lower bound {q1} pts must be > 0", f"MRR lower bound {q2} must be > 0",
               "worst language typescript +3.3 pts (>= -10 each)",
               "confident-wrong delta -19.5 pts (<= 0), upper -16.6 pts (<= +5)",
               "false-alarm delta -0.5 pts (<= 0), upper +3.0 pts (<= +5)"]
    return [{"id": f"Q{i + 1}", "detail": d, "passed": p} for i, (d, p) in enumerate(zip(details, passed))]


def report(reference, **kw):
    return {"reference": reference,
            "validity": {"errors": [], "controls": {"random": {"passes": True}, "shuffled": {"passes": True}}},
            "arms": {ARM: {"gates": gates(**kw), "falseAlarmDelta": {"lower": -0.04, "point": -0.005, "upper": 0.03},
                           "verdict": "x"}}}


def costs_toml(pass_s=500.0, rss=500_000_000, size=139_954_554, ref_pass=500.0, ref_rss=500_000_000):
    return (f'[[variant]]\nname = "{G.JINA_INT8}"\npass_seconds = {ref_pass}\nmax_rss_bytes = {ref_rss}\n'
            f'model_bytes = 164456937\nquery_latency_ms = 19.0\n\n'
            f'[[variant]]\nname = "{ARM}"\npass_seconds = {pass_s}\nmax_rss_bytes = {rss}\n'
            f'model_bytes = {size}\nquery_latency_ms = 31.0\n')


class Case(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        self.ga = report(G.JINA_INT8)
        self.gb = report(G.J_ARM, q1="+0.4", q2="+0.012")
        self.costs = {"toml": costs_toml(), "log": "load ok\n"}

    def run_rule(self, costs=True):
        ga, gb = self.root / "ga.json", self.root / "gb.json"
        ga.write_text(json.dumps(self.ga))
        gb.write_text(json.dumps(self.gb))
        argv = ["--ga", str(ga), "--gb", str(gb), "--arm", ARM]
        if costs:
            d = self.root / "costs"
            d.mkdir(exist_ok=True)
            (d / "costs.toml").write_text(self.costs["toml"])
            (d / "log.txt").write_text(self.costs["log"])
            argv += ["--costs", str(d)]
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            rc = G.main(argv)
        return rc, out.getvalue()

    def assert_verdict(self, rc, out, want_rc, first=None):
        self.assertEqual(rc, want_rc, out)
        if first is not None:
            self.assertIn(f"first failing clause: {first}", out.splitlines()[-1])


class Go(Case):
    def test_every_clause_passing_on_a_quiet_cost_pass_is_go(self):
        rc, out = self.run_rule()
        self.assert_verdict(rc, out, G.GO)
        self.assertEqual(out.splitlines()[-1], "verdict: GO")


class ReportValidity(Case):
    def test_validity_errors_make_it_inconclusive(self):
        self.ga["validity"]["errors"] = ["floor parity"]
        rc, out = self.run_rule()
        self.assert_verdict(rc, out, G.NO_GO)
        self.assertIn("inconclusive", out.splitlines()[-1])

    def test_a_failing_or_missing_control_makes_it_inconclusive(self):
        self.ga["validity"]["controls"]["shuffled"]["passes"] = False
        rc, out = self.run_rule()
        self.assert_verdict(rc, out, G.NO_GO)
        self.assertIn("inconclusive", out.splitlines()[-1])
        self.ga["validity"]["controls"] = {}
        rc, out = self.run_rule()
        self.assertIn("inconclusive", out.splitlines()[-1])

    def test_the_gb_reports_validity_is_not_read(self):
        self.gb["validity"]["errors"] = ["floor parity fails for a fine-tuned reference"]
        rc, out = self.run_rule()
        self.assert_verdict(rc, out, G.GO)


class GA(Case):
    def test_each_quality_gate_failing_alone_is_no_go_naming_it(self):
        for i in range(5):
            with self.subTest(gate=f"Q{i + 1}"):
                self.ga = report(G.JINA_INT8, passed=tuple(j != i for j in range(5)))
                rc, out = self.run_rule()
                self.assert_verdict(rc, out, G.NO_GO, f"G-A Q{i + 1} vs jina int8")


class GB(Case):
    def test_dmrr_lower_bound_not_above_0_is_no_go(self):
        self.gb = report(G.J_ARM, q1="+0.4", q2="-0.001", passed=(True, False, True, True, True))
        rc, out = self.run_rule()
        self.assert_verdict(rc, out, G.NO_GO, "G-B dMRR lower > 0 vs J")

    def test_dr10_lower_bound_is_read_at_the_low_end_of_its_rounding(self):
        # printed -0.9: true value >= -0.95, passes; printed -1.0: may be -1.04, fails; -1.1 fails
        for printed, want in (("-0.9", G.GO), ("-1.0", G.NO_GO), ("-1.1", G.NO_GO), ("+0.0", G.GO)):
            with self.subTest(printed=printed):
                self.gb = report(G.J_ARM, q1=printed, q2="+0.012", passed=(False, True, True, True, True))
                rc, out = self.run_rule()
                self.assert_verdict(rc, out, want, None if want == G.GO else "G-B dr@10 lower >= -1.0 pt vs J")

    def test_false_alarm_upper_vs_j_above_5_pts_is_no_go(self):
        self.gb["arms"][ARM]["falseAlarmDelta"]["upper"] = 0.05
        rc, out = self.run_rule()
        self.assert_verdict(rc, out, G.GO)
        self.gb["arms"][ARM]["falseAlarmDelta"]["upper"] = 0.0501
        rc, out = self.run_rule()
        self.assert_verdict(rc, out, G.NO_GO, "G-B Q5 upper <= +5 pts vs J")

    def test_gb_reads_the_bounds_not_the_gates_passed_flags_of_q3_to_q5(self):
        self.gb = report(G.J_ARM, q1="+0.4", q2="+0.012", passed=(True, True, False, False, False))
        rc, out = self.run_rule()
        self.assert_verdict(rc, out, G.GO)


class Costs(Case):
    def test_each_cost_ratio_past_its_limit_is_no_go(self):
        for kw, name in (({"pass_s": 750.1}, "C pass time <= 1.5x jina int8"),
                         ({"rss": 600_000_001}, "C max RSS <= 1.2x jina int8"),
                         ({"size": 162_000_001}, "C size <= 162 MB")):
            with self.subTest(clause=name):
                self.costs["toml"] = costs_toml(**kw)
                rc, out = self.run_rule()
                self.assert_verdict(rc, out, G.NO_GO, name)

    def test_costs_at_their_limits_pass(self):
        self.costs["toml"] = costs_toml(pass_s=750.0, rss=600_000_000, size=162_000_000)
        rc, out = self.run_rule()
        self.assert_verdict(rc, out, G.GO)

    def test_a_load_warning_with_passing_costs_is_go_pending(self):
        self.costs["log"] = "round 1\nWARN load 12.3 above 7\n"
        rc, out = self.run_rule()
        self.assert_verdict(rc, out, G.PENDING)
        self.assertIn("GO pending costs", out.splitlines()[-1])

    def test_a_failing_cost_under_load_is_no_go_not_pending(self):
        self.costs["log"] = "WARN load 30\n"
        self.costs["toml"] = costs_toml(size=170_000_000)
        rc, out = self.run_rule()
        self.assert_verdict(rc, out, G.NO_GO, "C size <= 162 MB")

    def test_no_cost_pass_is_no_go(self):
        rc, out = self.run_rule(costs=False)
        self.assert_verdict(rc, out, G.NO_GO, "C costs (no cost pass given)")
        self.assertIn("C costs: FAIL (no cost pass given)", out)

    def test_a_quality_failure_is_named_before_a_cost_failure(self):
        self.ga = report(G.JINA_INT8, passed=(True, True, True, True, False))
        self.costs["toml"] = costs_toml(size=170_000_000)
        rc, out = self.run_rule()
        self.assert_verdict(rc, out, G.NO_GO, "G-A Q5 vs jina int8")


class BadInput(Case):
    def test_wrong_reference_missing_arm_or_non_quality_details_exit_2(self):
        cases = {
            "wrong reference": lambda: self.ga.update(reference=G.J_ARM),
            "missing arm": lambda: self.gb["arms"].pop(ARM),
            "non-quality Q1": lambda: self.gb["arms"][ARM]["gates"][0].update(
                detail="recall@10 delta -2.0 pts (>= -3)"),
            "no falseAlarmDelta upper": lambda: self.gb["arms"][ARM]["falseAlarmDelta"].pop("upper"),
            "missing gate": lambda: self.ga["arms"][ARM]["gates"].pop(),
            "missing cost row": lambda: self.costs.update(toml=costs_toml().split("\n\n")[0] + "\n"),
        }
        base = (copy.deepcopy(self.ga), copy.deepcopy(self.gb), dict(self.costs))
        for name, plant in cases.items():
            with self.subTest(case=name):
                self.ga, self.gb, self.costs = copy.deepcopy(base[0]), copy.deepcopy(base[1]), dict(base[2])
                plant()
                rc, out = self.run_rule()
                self.assertEqual(rc, G.BAD, out)
                self.assertTrue(out.startswith("bad input"), out)


@unittest.skipUnless((GM736 / "s6-report.json").is_file() and (GM736 / "s6b-report.json").is_file(),
                     f"no GM-736 stored reports at {GM736}")
class Smoke(unittest.TestCase):
    def test_gm736_cre_base_int8_reports_are_no_go_first_at_ga_q5(self):
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            rc = G.main(["--ga", str(GM736 / "s6-report.json"), "--gb", str(GM736 / "s6b-report.json"),
                         "--arm", "coderankembed-int8sq-structured", "--costs", str(GM736 / "costs")])
        self.assertEqual(rc, G.NO_GO, out.getvalue())
        self.assertIn("first failing clause: G-A Q5 vs jina int8", out.getvalue().splitlines()[-1])


if __name__ == "__main__":
    unittest.main()
