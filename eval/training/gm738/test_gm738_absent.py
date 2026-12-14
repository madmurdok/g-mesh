"""Tests of absent.py (docs/design/GM-738-absent-negatives.md section 5, behaviours 7 and 8,
and the S13 hard-tier fill): donors, tiers at the base D6 floor of Y's language, tier
counts, determinism, the verdict filter and the export's hard shortfall fill and STOP.
numpy only; no judge call, no embedding.

Run: python -m unittest discover -s eval/training/gm738 -p 'test_gm738_absent.py'
"""

import argparse
import contextlib
import io
import json
import sys
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
sys.path.insert(0, str(HERE.parent))
import absent as A  # noqa: E402

try:
    import numpy as np
except ImportError:  # pragma: no cover
    np = None


def query(repo, target, i, split="train", language="go"):
    return {"id": f"{repo}-{target}-q{i}", "repo": repo, "target": f"{repo}:{target}", "split": split,
            "language": language, "text": f"text {repo} {target} {i}"}


CORPORA = {"ga": {"split": "train", "language": "go"}, "gb": {"split": "train", "language": "go"},
           "py": {"split": "train", "language": "python"}, "rs": {"split": "train", "language": "rust"},
           "gd": {"split": "dev", "language": "go"}}


def queries():
    out = []
    for repo, c in CORPORA.items():
        for t in range(6):
            for i in range(3):
                out.append(query(repo, f"t{t}", i, c["split"], c["language"]))
    # a dev-split query of a train repo is never a train donor
    out.append(dict(query("ga", "t9", 0, "dev"), split="dev"))
    return out


@unittest.skipIf(np is None, "numpy does not import")
class Donors(unittest.TestCase):
    def test_no_donor_from_y_the_split_is_respected_and_one_query_per_donor_target(self):
        split_of = {r: c["split"] for r, c in CORPORA.items()}
        d = A.pick_donors(queries(), "ga", "train", split_of, np.random.default_rng(1))
        self.assertTrue(d)
        self.assertNotIn("ga", {q["repo"] for q in d})
        self.assertNotIn("gd", {q["repo"] for q in d})
        self.assertTrue(all(q["split"] == "train" for q in d))
        targets = [q["target"] for q in d]
        self.assertEqual(len(targets), len(set(targets)))
        self.assertEqual(len(d), 3 * 6)
        self.assertEqual(d, A.pick_donors(queries(), "ga", "train", split_of, np.random.default_rng(1)))


@unittest.skipIf(np is None, "numpy does not import")
class Select(unittest.TestCase):
    def max_cos(self, table):
        return lambda y, donors: [table(y, q) for q in donors]

    def test_tier_is_cut_at_the_base_d6_floor_of_ys_language_not_the_donors(self):
        # every donor scores 0.50: >= go's 0.51? no; >= python's 0.47 yes; rust 0.57 no
        rows, _ = A.select_rows(queries(), CORPORA, "train", self.max_cos(lambda y, q: 0.50),
                                sizes={"hard": 100, "random": 100})
        tiers = {(r["repo"], r["tier"]) for r in rows}
        self.assertEqual({t for y, t in tiers if y == "py"}, {"hard"})
        self.assertEqual({t for y, t in tiers if y in ("ga", "gb", "rs")}, {"random"})
        # a python donor at 0.50 posed against a go repo is random (go's floor), against python hard
        self.assertTrue(any(r["donorLanguage"] == "python" and r["repo"] == "ga" and r["tier"] == "random"
                            for r in rows))
        self.assertTrue(any(r["donorLanguage"] == "go" and r["repo"] == "py" and r["tier"] == "hard" for r in rows))
        rows, _ = A.select_rows(queries(), CORPORA, "train", self.max_cos(lambda y, q: 0.51),
                                sizes={"hard": 100, "random": 100})
        self.assertEqual({r["tier"] for r in rows if r["language"] == "go"}, {"hard"})
        self.assertEqual(A.D6_BASE, {"go": 0.51, "python": 0.47, "rust": 0.57, "typescript": 0.46})

    def test_tier_counts_spread_evenly_and_the_same_seed_gives_the_same_rows(self):
        cos = self.max_cos(lambda y, q: 0.9 if int(q["id"][-1]) == 0 else 0.1)
        sizes = {"hard": 7, "random": 9}
        rows, report = A.select_rows(queries(), CORPORA, "train", cos, sizes=sizes)
        go = [r for r in rows if r["language"] == "go"]
        self.assertEqual(sum(r["tier"] == "hard" for r in go), 7)
        self.assertEqual(sum(r["tier"] == "random" for r in go), 9)
        per = {y: sum(r["repo"] == y and r["tier"] == "random" for r in go) for y in ("ga", "gb")}
        self.assertLessEqual(abs(per["ga"] - per["gb"]), 1)
        self.assertEqual(report["go/hard"]["got"], 7)
        self.assertEqual(sorted(r["order"] for r in go if r["tier"] == "hard"), list(range(7)))
        self.assertEqual(rows, A.select_rows(queries(), CORPORA, "train", cos, sizes=sizes)[0])
        self.assertNotEqual(rows, A.select_rows(queries(), CORPORA, "train", cos, seed=1, sizes=sizes)[0])
        self.assertTrue(all(r["donorRepo"] != r["repo"] for r in rows))
        self.assertTrue(all(CORPORA[r["donorRepo"]]["split"] == "train" for r in rows))

    def test_dev_selection_draws_dev_donors_only(self):
        corpora = dict(CORPORA, gd2={"split": "dev", "language": "go"})
        qs = queries() + [query("gd2", f"t{t}", 0, "dev") for t in range(4)]
        rows, _ = A.select_rows(qs, corpora, "dev", self.max_cos(lambda y, q: 0.1), sizes={"hard": 5, "random": 5})
        self.assertTrue(rows)
        self.assertEqual({(r["repo"], r["donorRepo"]) for r in rows}, {("gd", "gd2"), ("gd2", "gd")})

    def test_allocate_and_quotas(self):
        got = A.allocate({"a": 5, "b": 1, "c": 5}, 8)
        self.assertEqual(sum(got.values()), 8)
        self.assertEqual(got["b"], 1)
        self.assertLessEqual(abs(got["a"] - got["c"]), 1)
        self.assertEqual(A.allocate({"a": 2, "b": 1}, 9), {"a": 2, "b": 1})
        self.assertEqual(A.quotas("dev"), ({"hard": 75, "random": 75}, {"hard": 113, "random": 113}))
        self.assertEqual(A.quotas("train")[0], {"hard": 500, "random": 500})


class Verdicts(unittest.TestCase):
    def test_any_answer_partial_or_unjudged_candidate_drops_the_row(self):
        rows = [{"id": i, "negatives": [{"key": "k1"}, {"key": "k2"}]} for i in ("ok", "ans", "part", "unj")]
        rows.append({"id": "empty", "negatives": []})
        v = {}
        for i, second in (("ok", "non-answer"), ("ans", "answers"), ("part", "partial"), ("unj", None)):
            v[(i, "k1")] = {"verdict": "non-answer"}
            if second:
                v[(i, "k2")] = {"verdict": second}
        kept, dropped = A.keep_absent(rows, v)
        self.assertEqual([r["id"] for r in kept], ["ok"])
        self.assertEqual([c["judge"]["verdict"] for c in kept[0]["negatives"]], ["non-answer", "non-answer"])
        self.assertEqual([d["id"] for d in dropped], ["ans", "part", "unj", "empty"])


def tiered(lang, hard, rand):
    rows = [{"id": f"{lang}-h{i}", "language": lang, "tier": "hard", "order": hard - i} for i in range(hard)]
    return rows + [{"id": f"{lang}-r{i}", "language": lang, "tier": "random", "order": i} for i in range(rand)]


class Export(unittest.TestCase):
    def test_a_hard_shortfall_is_filled_from_random_up_to_the_count(self):
        out, short, hard_short = A.export_rows(tiered("go", 60, 110), "dev")
        self.assertEqual(len(out), 150)
        self.assertEqual(sum(r["tier"] == "hard" for r in out), 60)
        self.assertEqual([r["id"] for r in out if r["tier"] == "random"], [f"go-r{i}" for i in range(90)])
        self.assertEqual((short, hard_short), ({}, {"go": 60}))

    def test_a_total_shortfall_is_short(self):
        out, short, hard_short = A.export_rows(tiered("go", 60, 50) + tiered("rust", 80, 80), "dev")
        self.assertEqual(short, {"go": 110})
        self.assertEqual(hard_short, {"go": 60})
        rust = [r for r in out if r["language"] == "rust"]
        self.assertEqual(sum(r["tier"] == "hard" for r in rust), 75)
        self.assertEqual(len(rust), 150)

    def test_the_first_rows_by_order_are_kept(self):
        out, _, _ = A.export_rows(tiered("go", 100, 100), "dev")
        hard = [r for r in out if r["tier"] == "hard"]
        self.assertEqual(sorted(r["order"] for r in hard), list(range(1, 76)))

    def export(self, rows_by_split, allow_short=False):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        out = Path(tmp.name)
        for split, rows in rows_by_split.items():
            p = A.stage_path(out, "guarded", split)
            p.parent.mkdir(parents=True, exist_ok=True)
            p.write_text("".join(json.dumps(r) + "\n" for r in rows))
        with contextlib.redirect_stdout(io.StringIO()):
            try:
                A.cmd_export(argparse.Namespace(out=str(out), allow_short=allow_short))
                code = None
            except SystemExit as e:
                code = e.code
        return out, code, json.loads((out / "manifest.json").read_text())

    def test_export_records_hard_short_and_stops_on_a_total_shortfall(self):
        full = {"train": tiered("go", 400, 700), "dev": tiered("go", 60, 110)}
        out, code, man = self.export(full)
        self.assertIsNone(code)
        self.assertEqual(man["hardShort"], {"train": {"go": 400}, "dev": {"go": 60}})
        self.assertEqual(man["short"], {})
        self.assertIn("hard tier short", (out / "card.md").read_text())
        _, code, man = self.export({"train": tiered("go", 400, 700), "dev": tiered("go", 60, 50)})
        self.assertIn("STOP", str(code))
        self.assertEqual(man["short"], {"dev": {"go": 110}})
        _, code, _ = self.export({"train": tiered("go", 400, 700), "dev": tiered("go", 60, 50)}, allow_short=True)
        self.assertIsNone(code)


if __name__ == "__main__":
    unittest.main()
