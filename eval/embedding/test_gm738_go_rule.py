"""Tests of the GM-738 go rule and its matched false-alarm floors (docs/design/
GM-738-absent-negatives.md section 4, D4, and section 5 behaviours 11 and 12):
gm738_go_rule.py's clauses on planted bootstrap JSONs, the VOID verdicts (MIS, SEL), and
gm697_floor_refit.matched_floors / q5_floor_sensitivity.fit_floors with per-language rates.
stdlib only.

Run: python -m unittest discover -s eval/embedding -p 'test_gm738_go_rule.py'
"""

import contextlib
import copy
import io
import json
import math
import sys
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import gm738_go_rule as GR  # noqa: E402
import q5_floor_sensitivity as q5  # noqa: E402

LANGS = ("go", "python", "rust", "typescript")


def ci(point, hi):
    return {"point": point, "lo": point - 0.05, "hi": hi}


def stage_a(cwa_hi=-0.02, cwp_hi=0.01, base=0.55, cand=0.545):
    return {"rows": {"NL/pooled": {"cw_abs": ci(-0.05, cwa_hi), "cw_pos": ci(0.0, cwp_hi)}},
            "nl_mrr": {"base": base, "cand": cand}}


def stage_b(cwp_hi=-0.01, lang_point=-0.01, cwa_hi=0.02, misled=0.01, bad_lang=None):
    rows = {"NL/pooled": {"cw_pos": ci(-0.03, cwp_hi), "cw_abs": ci(0.0, cwa_hi), "misled": ci(misled, 0.04)}}
    for lang in LANGS:
        rows[f"NL/{lang}"] = {"cw_pos": ci(lang_point if lang == bad_lang else -0.01, 0.0)}
    return {"rows": rows}


RATES = {lang: 0.01 for lang in LANGS}


def decide(**kw):
    with contextlib.redirect_stdout(io.StringIO()):
        return GR.decide(**kw)


class StageA(unittest.TestCase):
    def test_each_clause_flips(self):
        ok = [p for _, p, _ in GR.stage_a(stage_a())]
        self.assertEqual(ok, [True, True, True])
        self.assertEqual([p for _, p, _ in GR.stage_a(stage_a(cwa_hi=0.0))], [False, True, True])
        self.assertEqual([p for _, p, _ in GR.stage_a(stage_a(cwp_hi=0.03))], [True, True, True])
        self.assertEqual([p for _, p, _ in GR.stage_a(stage_a(cwp_hi=0.031))], [True, False, True])
        self.assertEqual([p for _, p, _ in GR.stage_a(stage_a(cand=0.540))], [True, True, True])
        self.assertEqual([p for _, p, _ in GR.stage_a(stage_a(cand=0.5399))], [True, True, False])

    def test_a_json_without_nl_mrr_stops(self):
        d = stage_a()
        del d["nl_mrr"]
        with self.assertRaises(SystemExit):
            GR.stage_a(d)


class StageB(unittest.TestCase):
    def flags(self, d, rates=RATES):
        return [p for _, p, _ in GR.stage_b(d, rates)]

    def test_each_clause_flips(self):
        self.assertEqual(self.flags(stage_b()), [True, True, True, True])
        self.assertEqual(self.flags(stage_b(cwp_hi=0.0)), [False, True, True, True])
        self.assertEqual(self.flags(stage_b(lang_point=0.001, bad_lang="rust")), [True, False, True, True])
        self.assertEqual(self.flags(stage_b(lang_point=0.0, bad_lang="rust")), [True, True, True, True])
        self.assertEqual(self.flags(stage_b(cwa_hi=0.05)), [True, True, True, True])
        self.assertEqual(self.flags(stage_b(cwa_hi=0.051)), [True, True, False, True])
        self.assertEqual(self.flags(stage_b(), dict(RATES, go=0.031)), [True, True, True, False])
        self.assertEqual(self.flags(stage_b(), dict(RATES, go=0.03)), [True, True, True, True])

    def test_missing_name_rates_stop(self):
        with self.assertRaises(SystemExit):
            GR.stage_b(stage_b(), {"go": 0.0})


class Decide(unittest.TestCase):
    def test_go_needs_stage_a_and_b1(self):
        self.assertEqual(decide(a_json=stage_a(), b1=stage_b(), b1_rates=RATES)[0], "GO")
        self.assertEqual(decide(a_json=stage_a(cwa_hi=0.01), b1=stage_b(), b1_rates=RATES)[0], "NO-GO")
        self.assertEqual(decide(a_json=stage_a(), b1=stage_b(cwa_hi=0.2), b1_rates=RATES)[0], "NO-GO")
        self.assertEqual(decide(a_json=stage_a())[0], "NO-GO")
        self.assertEqual(decide(a_json=stage_a(), stage_a_only=True)[0], "GO")

    def test_b0_is_reported_and_decides_nothing(self):
        v, res = decide(a_json=stage_a(), b1=stage_b(), b1_rates=RATES, b0=stage_b(cwp_hi=0.1), b0_rates=RATES)
        self.assertEqual(v, "GO")
        self.assertFalse(res["B0"])

    def test_a_mis_failure_voids_b1_instead_of_failing_it(self):
        v, res = decide(a_json=stage_a(), b1=stage_b(misled=0.021), b1_rates=RATES)
        self.assertEqual(v, "VOID")
        self.assertTrue(res["B1"])
        self.assertEqual(len(res["void"]), 1)
        self.assertIn("MIS", res["void"][0])
        self.assertEqual(decide(a_json=stage_a(), b1=stage_b(misled=0.02), b1_rates=RATES)[0], "GO")
        # void even when the D3 clauses fail too
        self.assertEqual(decide(a_json=stage_a(), b1=stage_b(misled=0.03, cwa_hi=0.2), b1_rates=RATES)[0], "VOID")

    def test_an_out_of_band_final_selection_is_void(self):
        res = {"best": {"epoch": 2, "mrr": 0.54},
               "absent": {"selection": {"rule": "absent", "band": 0.01, "ref": 0.56, "inBand": False,
                                        "fallback": "no epoch >= 1 in the MRR band; best MRR"}}}
        v, out = decide(a_json=stage_a(), b1=stage_b(), b1_rates=RATES, final_result=res)
        self.assertEqual(v, "VOID")
        self.assertIn("SEL", out["void"][0])
        inband = copy.deepcopy(res)
        inband["absent"]["selection"]["inBand"] = True
        self.assertEqual(decide(a_json=stage_a(), b1=stage_b(), b1_rates=RATES, final_result=inband)[0], "GO")
        with self.assertRaises(SystemExit):
            decide(a_json=stage_a(), final_result={"best": {"epoch": 1, "mrr": 0.5}})

    def test_main_exit_codes(self):
        with tempfile.TemporaryDirectory() as t:
            p = Path(t)

            def w(name, obj):
                (p / name).write_text(json.dumps(obj))
                return str(p / name)
            base = ["--stage-a", w("a.json", stage_a()), "--b1-name-rates", w("r.json", RATES)]
            with contextlib.redirect_stdout(io.StringIO()):
                self.assertEqual(GR.main(base + ["--b1", w("b1.json", stage_b())]), 0)
                self.assertEqual(GR.main(base + ["--b1", w("b1n.json", stage_b(cwp_hi=0.1))]), 1)
                self.assertEqual(GR.main(base + ["--b1", w("b1v.json", stage_b(misled=0.05))]), GR.VOID_EXIT)


def outcome(lang, top, positive=True, rank=1, mechanical=False, held_out=False):
    return {"language": lang, "top": top, "positive": positive, "rank": rank, "mechanical": mechanical,
            "held_out": held_out}


def pool(lang, lo, n, shift=0.0):
    return [outcome(lang, round(lo + 0.01 * i + shift, 4)) for i in range(n)]


class MatchedFloors(unittest.TestCase):
    def test_default_rate_path_is_the_three_percent_cut(self):
        outs = pool("go", 0.40, 60) + pool("rust", 0.30, 100) + [outcome("go", 0.01, rank=2),
                                                               outcome("go", 0.02, held_out=True)]
        floors, raw = q5.fit_floors(outs)
        self.assertEqual(q5.fit_floors(outs, None), (floors, raw))
        self.assertEqual(q5.fit_floors(outs, {}), (floors, raw))
        # k = floor(0.03 n): go 1 of 60 -> 0.41; rust 3 of 100 -> 0.33
        self.assertEqual(floors, {"go": 0.41, "rust": 0.33})
        self.assertEqual(raw["go"][1:], (1, 60))

    def test_a_rate_per_language_moves_only_that_language(self):
        outs = pool("go", 0.40, 60) + pool("rust", 0.30, 100)
        floors, _ = q5.fit_floors(outs, {"go": 0.15})
        self.assertEqual(floors, {"go": 0.49, "rust": 0.33})

    def test_the_base_matched_to_itself_returns_the_shipped_floors_and_an_arm_shifts_with_its_scores(self):
        sys.path.insert(0, str(HERE))
        try:
            import gm697_floor_refit as R
        except ImportError as e:  # pragma: no cover
            self.skipTest(f"gm697_floor_refit does not import: {e}")
        shipped = {"go": 0.49, "python": 0.52, "rust": 0.53, "typescript": 0.48}
        base = pool("go", 0.40, 60) + pool("python", 0.45, 50) + pool("rust", 0.50, 40) + pool("typescript", 0.30, 80)
        rates = R.base_rates(base, shipped)
        self.assertAlmostEqual(rates["go"], 9 / 60)
        self.assertAlmostEqual(rates["python"], 7 / 50)
        arm = [dict(o, top=round(o["top"] + 0.05, 4)) for o in base]
        floors, rates2, self_match = R.matched_floors(arm, base, shipped)
        self.assertEqual(rates2, rates)
        for lang in LANGS:
            self.assertLessEqual(abs(self_match[lang] - shipped[lang]), R.MATCH_TOL + 1e-9)
            self.assertTrue(math.isclose(floors[lang], shipped[lang] + 0.05, abs_tol=0.0101), lang)
        self.assertEqual(R.MATCH_TOL, 0.01)


if __name__ == "__main__":
    unittest.main()
