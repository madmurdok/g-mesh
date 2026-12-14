"""Tests of the GM-738 dev CW-absent and the epoch/config selection (docs/design/
GM-738-absent-negatives.md section 5, behaviours 5 and 6): trainlib.cw_absent,
trainlib.select_epoch, freeze.jabs_candidates and freeze.select_jabs. Needs the GM-730 venv
(trainlib imports torch); skipped without it.

Run: python -m unittest discover -s eval/training/gm730 -p 'test_gm738_select.py'
"""

import json
import sys
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
sys.path.insert(0, str(HERE.parents[1] / "gpu"))
import freeze as F  # noqa: E402
import make_jobs as MJ  # noqa: E402

try:
    import trainlib as L
except ImportError:  # pragma: no cover
    L = None

needs_trainlib = unittest.skipIf(L is None, "trainlib does not import (GM-730 venv: numpy, torch)")


def h(epoch, mrr, cw):
    return {"epoch": epoch, "mrr": mrr, "cwAbsent": cw}


@needs_trainlib
class CwAbsent(unittest.TestCase):
    def test_floor_is_three_percent_of_the_right_top_positives_per_language_and_equals_a_hand_fixture(self):
        # 40 right-top go positives 0.500 .. 0.890 (k = floor(0.03 * 40) = 1: the 2nd lowest, 0.51);
        # wrong-top positives never enter the floor
        pos = [("go", 0.50 + 0.01 * i, True) for i in range(40)] + [("go", 0.05, False), ("go", 0.06, False)]
        pos += [("rust", 0.70, True), ("rust", 0.10, False)]
        rows = [("a", "c1", "go", 0.515), ("b", "c1", "go", 0.505), ("c", "c2", "go", 0.9),
                ("d", "c3", "rust", 0.69), ("e", "c3", "python", 0.99)]
        got = L.cw_absent(pos, rows)
        self.assertEqual(got["floors"], {"go": 0.51, "rust": 0.7})
        self.assertEqual(got["indicators"], [["a", "c1", "go", 1, 0.515], ["b", "c1", "go", 0, 0.505],
                                             ["c", "c2", "go", 1, 0.9], ["d", "c3", "rust", 0, 0.69]])
        self.assertEqual(got["byLanguage"], {"go": 2 / 3, "rust": 0.0})
        self.assertAlmostEqual(got["pooled"], (2 / 3 + 0.0) / 2)

    def test_rate_is_three_percent(self):
        self.assertEqual(L.ABSENT_RATE, 0.03)


@needs_trainlib
class SelectEpoch(unittest.TestCase):
    def test_mrr_rule_is_js_first_maximum_epoch_zero_included(self):
        self.assertEqual(L.select_epoch([h(0, 0.6, 0.9), h(1, 0.6, 0.1), h(2, 0.5, 0.0)], "mrr"), 0)
        self.assertEqual(L.select_epoch([h(0, 0.5, 0.9), h(1, 0.6, 0.1), h(2, 0.6, 0.0)], "mrr"), 1)

    def test_band_excludes_a_lower_absent_epoch_below_it(self):
        hist = [h(0, 0.50, 0.0), h(1, 0.600, 0.5), h(2, 0.585, 0.1), h(3, 0.595, 0.3)]
        self.assertEqual(L.select_epoch(hist, "absent", 0.010), 3)
        # a wider band lets epoch 2 in
        self.assertEqual(L.select_epoch(hist, "absent", 0.020), 2)

    def test_epoch_zero_is_never_selected_by_the_absent_rule(self):
        self.assertEqual(L.select_epoch([h(0, 0.6, 0.0), h(1, 0.6, 0.5)], "absent", 0.01), 1)

    def test_ties_go_to_the_higher_mrr_then_the_earlier_epoch(self):
        self.assertEqual(L.select_epoch([h(0, 0.5, 1), h(1, 0.600, 0.3), h(2, 0.605, 0.3)], "absent", 0.01), 2)
        self.assertEqual(L.select_epoch([h(0, 0.5, 1), h(1, 0.600, 0.3), h(2, 0.600, 0.3)], "absent", 0.01), 1)

    def test_a_fixed_reference_with_no_epoch_in_its_band_selects_none(self):
        hist = [h(0, 0.5, 1), h(1, 0.60, 0.3), h(2, 0.61, 0.2)]
        self.assertIsNone(L.select_epoch(hist, "absent", 0.01, ref=0.7))
        self.assertEqual(L.select_epoch(hist, "absent", 0.01, ref=0.605), 2)
        self.assertEqual(L.select_epoch(hist, "absent", 0.01, ref=0.61), 2)


def indicators(n, x, cluster_of=lambda i: f"c{i % 4}"):
    return [[f"r{i}", cluster_of(i), "go" if i % 2 else "rust", x, 0.5] for i in range(n)]


class JabsRun:
    """A pulled jabs grid run: out/<config>/result.json and train.json per grid config."""

    def __init__(self, root, hists, best_epoch, ind):
        self.dir = Path(root) / "run"
        for name, args in MJ.grid("jabs"):
            d = self.dir / "out" / name
            d.mkdir(parents=True)
            hist = hists[name]
            be = best_epoch[name]
            (d / "result.json").write_text(json.dumps(
                {"route": "jabs", "name": name, "args": args,
                 "best": {"epoch": be, "mrr": hist[be]["mrr"], "recall@10": 0.5},
                 "base": {"mrr": hist[0]["mrr"], "recall@10": 0.4}, "gain": {"mrr": 0, "lower": 0, "upper": 0}}))
            (d / "train.json").write_text(json.dumps(
                {"history": hist, "absent": {"devAbsent": {str(x["epoch"]): {"indicators": ind[name]}
                                                           for x in hist}}}))


@needs_trainlib
class SelectJabs(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)

    def run_dir(self, l0_e1=0.546, l0_ind=1):
        hists = {"abs-l0": [h(0, 0.50, 0.5), h(1, l0_e1, 0.40), h(2, 0.53, 0.45)],
                 "abs-l0.5": [h(0, 0.50, 0.5), h(1, 0.50, 0.30), h(2, l0_e1 - 0.001, 0.20)],
                 "abs-l2": [h(0, 0.50, 0.5), h(1, l0_e1 - 0.006, 0.20), h(2, 0.50, 0.25)],
                 "abs-l8": [h(0, 0.50, 0.5), h(1, l0_e1 - 0.016, 0.05), h(2, 0.40, 0.01)]}
        best = {n: max(range(3), key=lambda e: (hists[n][e]["mrr"], -e)) for n in hists}
        ind = {n: indicators(24, l0_ind if n == "abs-l0" else 0) for n in hists}
        return JabsRun(self.tmp.name, hists, best, ind).dir

    def test_the_band_is_abs_l0s_best_mrr_and_the_lowest_cw_absent_inside_it_wins_ties_to_the_higher_mrr(self):
        e = F.select_jabs(self.run_dir(), resamples=200)
        # abs-l8 epoch 1 (cw 0.05) is 0.016 below abs-l0's best: outside the band
        self.assertEqual((e["name"], e["epoch"]), ("abs-l0.5", 2))
        self.assertEqual(e["mrrRef"], 0.546)
        self.assertEqual(e["args"], dict(MJ.grid("jabs"))["abs-l0.5"] + ["--mrr-ref", repr(0.546)])
        self.assertEqual(e["replica"], {"name": "abs-l0", "epoch": 1, "mrr": 0.546, "cwAbsent": 0.40})
        self.assertTrue(e["s1"]["pass"])
        self.assertTrue(e["s4"]["pass"])
        self.assertEqual(e["s4"]["gain"]["point"], -1.0)

    def test_s1_fails_when_abs_l0s_epoch_one_is_not_js(self):
        e = F.select_jabs(self.run_dir(l0_e1=0.5500), resamples=200)
        self.assertFalse(e["s1"]["pass"])
        self.assertEqual(e["s1"]["value"], 0.55)

    def test_s4_fails_without_a_cw_absent_drop(self):
        e = F.select_jabs(self.run_dir(l0_ind=0), resamples=200)
        self.assertFalse(e["s4"]["pass"])

    def test_abs_l0_keeps_js_selection_rule(self):
        grid = dict(MJ.grid("jabs"))
        self.assertNotIn("--select", grid["abs-l0"])
        self.assertEqual(grid["abs-l0"][grid["abs-l0"].index("--absent-weight") + 1], "0")
        for n in ("abs-l0.5", "abs-l2", "abs-l8"):
            self.assertEqual(grid[n][grid[n].index("--select") + 1], "absent")

    def test_candidate_ties_go_to_the_config_name_then_the_epoch(self):
        hist = {"b": {"history": [h(0, 0.5, 0.0), h(1, 0.6, 0.2), h(2, 0.6, 0.2)]},
                "a": {"history": [h(0, 0.5, 0.0), h(2, 0.6, 0.2)]}}
        got = [(n, x["epoch"]) for n, x in F.jabs_candidates(hist, 0.6)]
        self.assertEqual(got, [("a", 2), ("b", 1), ("b", 2)])


if __name__ == "__main__":
    unittest.main()
