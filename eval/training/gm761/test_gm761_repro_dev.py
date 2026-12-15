"""repro_dev.py (fallback G's dev reproduce check, docs/design/GM-761-round3.md section 3): the final run's
own dev at the fixed epoch must reproduce the grid's within NL 0.003 and names 0.010, and the run must have kept
that epoch. Pure python; run with any interpreter."""
import contextlib
import io
import json
import tempfile
import unittest
from pathlib import Path

import sys

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import repro_dev as RD  # noqa: E402

CFG = HERE / "final_configs_cre3.json"
ENTRY = {"epoch": 1, "dev": {"mrr": 0.5, "nameMrr": 0.8}, "reproduce": {"mrrTol": 0.003, "nameMrrTol": 0.010}}


def train(mrr=0.5, name=0.8, rule="fixed", epoch=1):
    return {"selection": {"rule": rule, "inBand": True}, "config": {"select": rule, "epoch": epoch},
            "history": [{"epoch": 0, "mrr": 0.1, "nameMrr": 0.1}, {"epoch": epoch, "mrr": mrr, "nameMrr": name},
                        {"epoch": 2, "mrr": 0.9, "nameMrr": 0.9}]}


class Check(unittest.TestCase):
    def test_an_exact_reproduce_passes(self):
        ok, rep = RD.check(ENTRY, train())
        self.assertTrue(ok)
        self.assertTrue(rep["pass"])

    def test_inside_both_tolerances_passes_in_both_directions(self):
        for d in (-1, 1):
            with self.subTest(sign=d):
                self.assertTrue(RD.check(ENTRY, train(0.5 + d * 0.002, 0.8 + d * 0.009))[0])

    def test_the_tolerance_edges_pass_and_just_past_them_fail(self):
        # edge values are built from the entry's own tolerances; a diff is computed as abs(run - grid)
        edge_mrr, edge_name = 0.5 + 0.003, 0.8 + 0.010
        diff_mrr, diff_name = abs(edge_mrr - 0.5), abs(edge_name - 0.8)
        entry = {**ENTRY, "reproduce": {"mrrTol": diff_mrr, "nameMrrTol": diff_name}}
        self.assertTrue(RD.check(entry, train(edge_mrr, edge_name))[0])
        self.assertFalse(RD.check(entry, train(edge_mrr + 1e-6, edge_name))[0])
        self.assertFalse(RD.check(entry, train(edge_mrr, edge_name + 1e-6))[0])

    def test_an_nl_miss_alone_fails_and_a_names_miss_alone_fails(self):
        self.assertFalse(RD.check(ENTRY, train(mrr=0.5 + 0.004))[0])
        self.assertFalse(RD.check(ENTRY, train(mrr=0.5 - 0.004))[0])
        self.assertFalse(RD.check(ENTRY, train(name=0.8 + 0.02))[0])
        self.assertFalse(RD.check(ENTRY, train(name=0.8 - 0.02))[0])

    def test_a_wrong_selected_epoch_rule_fails_even_when_the_numbers_match(self):
        for sel in ("name", "mrr"):
            ok, rep = RD.check(ENTRY, train(rule=sel))
            self.assertFalse(ok, sel)
            self.assertIn("not the fixed epoch 1", rep["problem"])
        t = train()
        del t["selection"]
        self.assertFalse(RD.check(ENTRY, t)[0])

    def test_a_missing_epoch_row_or_name_mrr_fails(self):
        t = train()
        t["history"] = [h for h in t["history"] if h["epoch"] != 1]
        ok, rep = RD.check(ENTRY, t)
        self.assertFalse(ok)
        self.assertIn("no epoch 1", rep["problem"])
        t = train()
        del t["history"][1]["nameMrr"]
        self.assertFalse(RD.check(ENTRY, t)[0])
        self.assertFalse(RD.check(ENTRY, {})[0])

    def test_the_entrys_epoch_picks_the_row(self):
        t = train(mrr=0.4, name=0.5)  # epoch 1 off the grid, epoch 2 on it
        t["history"][2].update(mrr=0.5, nameMrr=0.8)
        self.assertFalse(RD.check(ENTRY, t)[0])
        t["config"]["epoch"] = 2
        self.assertTrue(RD.check({**ENTRY, "epoch": 2}, t)[0])

    def test_a_run_that_kept_another_epoch_fails_even_when_the_numbers_match(self):
        t = train()
        t["config"]["epoch"] = 2
        ok, rep = RD.check(ENTRY, t)
        self.assertFalse(ok)
        self.assertIn("not the fixed epoch 1", rep["problem"])
        del t["config"]
        self.assertFalse(RD.check(ENTRY, t)[0])


class Main(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        self.final = self.root / "final.json"
        self.final.write_text(json.dumps({"cre3": ENTRY}))

    def run_main(self, t, *extra):
        run = self.root / "run"
        (run / "out" / "final").mkdir(parents=True, exist_ok=True)
        if t is not None:
            (run / "out" / "final" / "train.json").write_text(json.dumps(t))
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            rc = RD.main(["--run", str(run), "--final", str(self.final), "--route", "cre3", *extra])
        return rc, out.getvalue()

    def test_pass_exits_0_and_writes_the_report(self):
        rep = self.root / "r.json"
        rc, out = self.run_main(train(), "--out", str(rep))
        self.assertEqual(rc, 0)
        self.assertIn("PASS", out)
        self.assertTrue(json.loads(rep.read_text())["pass"])

    def test_a_miss_exits_2_and_says_fail(self):
        rc, out = self.run_main(train(name=0.7))
        self.assertEqual(rc, 2)
        self.assertIn("FAIL", out)

    def test_a_wrong_epoch_selection_exits_2(self):
        self.assertEqual(self.run_main(train(rule="name"))[0], 2)

    def test_a_missing_train_json_exits_2(self):
        rc, out = self.run_main(None)
        self.assertEqual(rc, 2)
        self.assertIn("missing", out)

    def test_a_missing_epoch_row_exits_2(self):
        t = train()
        t["history"] = t["history"][:1]
        self.assertEqual(self.run_main(t)[0], 2)

    def test_the_committed_cre3_entry_reproduces_itself_and_misses_a_drifted_run(self):
        e = json.loads(CFG.read_text())["cre3"]
        same = train(e["dev"]["mrr"], e["dev"]["nameMrr"], epoch=e["epoch"])
        self.assertTrue(RD.check(e, same)[0])
        self.assertFalse(RD.check(e, train(e["dev"]["mrr"], e["dev"]["nameMrr"] - 0.02, epoch=e["epoch"]))[0])
        self.assertEqual((e["dev"]["mrr"], e["dev"]["nameMrr"]), (0.5674735730231723, 0.8565308946056073))


if __name__ == "__main__":
    unittest.main()
