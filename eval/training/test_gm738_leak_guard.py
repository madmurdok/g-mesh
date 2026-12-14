"""Tests of the GM-738 absent-concept leak check (leak_guard.run_guard(absent=True);
docs/design/GM-738-absent-negatives.md section 5, behaviour 9): an eval absent query,
including one of the v2 study, planted verbatim or as a paraphrase above ABSENT_COSINE,
removes the absent row; a row below it stays. A fake encoder with fixed cosines stands in
for jina. numpy only.

Run: python -m unittest discover -s eval/training -p 'test_gm738_leak_guard.py'
"""

import hashlib
import json
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import leak_guard as G  # noqa: E402

try:
    import numpy as np
except ImportError:  # pragma: no cover
    np = None

ABSENT_V2 = "render a pie chart of quarterly revenue split by region"
ABSENT_GM398 = "compile a shader program for the gpu pipeline"
PARAPHRASE = "draw circular diagram showing sales per area each quarter"
NEAR_BUT_BELOW = "plot monthly costs as stacked bars"
DIM = 64


def write_jsonl(path, rows):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text("".join(json.dumps(r) + "\n" for r in rows))


class FixedEncoder:
    """Unit vectors with planted cosines: PARAPHRASE 0.87 and NEAR_BUT_BELOW 0.80 to ABSENT_V2;
    every other text a random unit vector (near-orthogonal to all)."""

    def __init__(self, *_args, **_kwargs):
        pass

    @staticmethod
    def vec(t):
        v = np.zeros(DIM, np.float32)
        if t == ABSENT_V2:
            v[0] = 1
        elif t == PARAPHRASE:
            v[0], v[1] = 0.87, (1 - 0.87 ** 2) ** 0.5
        elif t == NEAR_BUT_BELOW:
            v[0], v[2] = 0.80, 0.60
        else:
            seed = int(hashlib.sha256(t.encode()).hexdigest()[:8], 16)
            v[3:] = np.random.default_rng(seed).standard_normal(DIM - 3)
        return v / np.linalg.norm(v)

    def embed(self, texts):
        return np.stack([self.vec(t) for t in texts]) if texts else np.zeros((0, DIM), np.float32)


@unittest.skipIf(np is None, "numpy does not import")
class AbsentConcept(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        t = Path(self.tmp.name)
        self.root = t / "eval"
        write_jsonl(self.root / "queries" / "gin.jsonl", [{"id": "g-1", "text": "route a request to its handler"},
                                                          {"id": "g-2", "kind": "absent", "text": ABSENT_GM398}])
        write_jsonl(self.root / "v2" / "new" / "queries" / "excalidraw.jsonl",
                    [{"id": "x-7", "kind": "absent", "text": ABSENT_V2}])
        self.pins = {str(p.relative_to(self.root)): hashlib.sha256(p.read_bytes()).hexdigest()
                     for p in sorted(self.root.rglob("*.jsonl"))}
        self.toml = t / "corpora.toml"
        self.toml.write_text('[[corpus]]\nid = "gin"\nsource = "https://github.com/gin-gonic/gin.git"\n')
        self.work = t / "work"
        self.work.mkdir()
        self.prompt = t / "generate.md"
        self.prompt.write_text("```fewshot\nsum the sizes of open files\nlist pending timers\n```\n")
        self.rows = [{"id": f"abs-{i}", "repo": "train-a", "text": text, "positives": [], "answersAlso": [],
                      "negatives": []}
                     for i, text in enumerate([ABSENT_V2, PARAPHRASE, NEAR_BUT_BELOW, "count the bytes of a buffer",
                                               ABSENT_GM398])]
        self.repos = {"train-a": {"url": "https://example.org/train-a.git"}}

    def guard(self, absent):
        with mock.patch.object(G, "Encoder", FixedEncoder):
            return G.run_guard(self.rows, {}, self.repos, self.root, self.work, self.prompt, self.work / "cache",
                               pins=self.pins, eval_corpora_toml=self.toml, absent=absent)

    def test_eval_absent_queries_come_from_every_study_and_only_of_kind_absent(self):
        self.assertEqual(G.eval_absent_queries(self.root), [("gm398:g-2", ABSENT_GM398), ("v2/new:x-7", ABSENT_V2)])

    def test_a_verbatim_and_a_paraphrased_eval_absent_text_are_dropped_and_a_row_below_the_cut_stays(self):
        hits, report = self.guard(True)
        concept = {h["rows"][0]: h["eval"] for h in hits if h["check"] == "absent-concept"}
        self.assertEqual(concept, {"abs-0": "v2/new:x-7", "abs-1": "v2/new:x-7", "abs-4": "gm398:g-2"})
        kept = [r["id"] for r in G.filter_rows(self.rows, hits)]
        self.assertEqual(kept, ["abs-2", "abs-3"])
        ab = report["nearestEvalAbsentCosine"]
        self.assertEqual((ab["threshold"], ab["evalAbsentQueries"], ab["dropped"]), (0.85, 2, 3))
        self.assertEqual(report["hitsPerCheck"]["absent-concept"], 3)

    def test_the_paraphrase_is_caught_only_by_the_absent_concept_check(self):
        self.assertEqual(G.ABSENT_COSINE, 0.85)
        hits, report = self.guard(False)
        self.assertNotIn("abs-1", {i for h in hits for i in h["rows"]})
        self.assertNotIn("nearestEvalAbsentCosine", report)


if __name__ == "__main__":
    unittest.main()
