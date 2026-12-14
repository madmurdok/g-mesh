"""Tests of the GM-738 absent term in train_encoder.py (docs/design/GM-738-absent-negatives.md
section 5, behaviours 1-4 and 6, and the S13 out-of-band final run) on the tiny GM-730 world
(gm730_fixture.py) plus a tiny absent-v1 export written here. No download; CPU only; every run
is in-process. Skipped without the GM-730 venv (torch, transformers, peft, onnx, onnxruntime).

Run: python -m unittest discover -s eval/training/gm730 -p 'test_gm738_train.py'
"""

import contextlib
import io
import itertools
import json
import math
import os
import sys
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest import mock

import numpy as np

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
sys.path.insert(0, str(HERE.parents[1] / "embedding"))
import gm730_fixture as GF  # noqa: E402

try:
    import onnx  # noqa: F401
    import onnxruntime  # noqa: F401
    import peft  # noqa: F401
    import tokenizers  # noqa: F401
    import torch
    import transformers  # noqa: F401
    import train_encoder as TE
    import trainlib as L
except ImportError:  # pragma: no cover
    torch = None

import gm738_go_rule as GR  # noqa: E402

needs_stack = unittest.skipIf(torch is None, "torch, transformers, peft, onnx or onnxruntime is not installed (GM-730 venv)")
ENC = ["--lr", "1e-3", "--epochs", "2", "--batch", "6", "--seed", "1", "--resamples", "50", "--eval-batch", "16",
       "--ckpt-minutes", "60", "--threads", "1", "--docs-per-query", "4", "--max-len-query", "32", "--max-len-doc", "32"]
J = ["--model", "jina", "--tau", "0.05", "--alpha", "0"]
RUN_NUMBER = itertools.count()


def write_absent(root, keys, repo, language):
    """A tiny absent.py export under root: train rows of the world's language (candidates =
    world keys), one train row of another language, one row whose candidates have no text,
    dev rows of the world's repo and one of a repo without dev nodes."""
    root = Path(root)
    root.mkdir(parents=True)
    train = [{"id": f"abs-t{i}", "repo": repo, "language": language, "text": f"f{i} body src",
              "negatives": [{"key": k} for k in keys[i:i + 5]]} for i in range(6)]
    train.append({"id": "abs-go", "repo": repo, "language": "go", "text": "f3 src", "negatives": [{"key": keys[3]}]})
    train.append({"id": "abs-none", "repo": repo, "language": language, "text": "f1",
                  "negatives": [{"key": "nowhere:x"}]})
    dev = [{"id": f"abs-d{i}", "repo": repo, "language": language, "text": f"f{i} src", "target": f"t{i}"}
           for i in range(4)]
    dev.append({"id": "abs-other", "repo": "elsewhere", "language": language, "text": "f2", "target": "t9"})
    files = {}
    for name, rows in (("train.jsonl", train), ("dev.jsonl", dev)):
        (root / name).write_text("".join(json.dumps(r) + "\n" for r in rows))
        files[name] = L.S.sha256_file(root / name)
    (root / "manifest.json").write_text(json.dumps({"version": "absent-v1", "files": files}))
    return root


@needs_stack
class AbsentWorld(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.tmp = tempfile.TemporaryDirectory()
        cls.addClassCleanup(cls.tmp.cleanup)
        cls.root = Path(cls.tmp.name)
        cls.world = GF.World(cls.root / "w")
        with mock.patch.dict(os.environ, cls.world.env()), mock.patch.object(GF.W, "VARIANT", GF.FX.VARIANT):
            cls.splits = cls.world.write_splits()
            cls.world.write_teacher(cls.splits)
            cls.world.write_snapshots()
            a = TE.parse(["--stage", "grid", "--out", str(cls.root / "probe")] + J + ENC)
            d = TE.Data(a)
        cls.language = d.train_q[0]["language"]
        cls.repo = d.dev_nodes[0]["repo"]
        cls.absent = write_absent(cls.root / "absent", sorted(d.texts), cls.repo, cls.language)

    def setUp(self):
        self.world.activate(self)

    def out(self, name):
        return str(self.root / "runs" / f"{next(RUN_NUMBER)}" / name)

    def args(self, *extra, stage="grid", name="r"):
        argv = ["--stage", stage, "--out", self.out(name)] + J + ENC + list(extra)
        return TE.parse(argv), argv

    def absent_args(self, weight, *extra, **kw):
        return self.args("--absent-dir", str(self.absent), "--absent-weight", str(weight), *extra, **kw)

    def run_main(self, a, argv):
        with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
            code = TE.run(a, argv)
        out = Path(a.out)
        return code, json.loads((out / "result.json").read_text()), json.loads((out / "train.json").read_text())

    def one_step(self, a, seed=0):
        """(train_step output, {param: grad}) of one step from a fixed init, no dropout."""
        L.setup_torch(a)
        data = TE.Data(a)
        toks = (L.tokenizer(L.S.path_of("jina"), 32), L.tokenizer(L.S.path_of("jina"), 32))
        torch.manual_seed(seed)
        model = TE.load_model("jina", a, torch.device("cpu"))
        model.eval()
        opt = torch.optim.AdamW(model.parameters(), lr=0.0)
        sched = torch.optim.lr_scheduler.LambdaLR(opt, lambda s: 1.0)
        neg_calls = []
        orig = TE.Data.sample_negatives

        def spy(self_, qi, q, k, seed_, epoch):
            got = orig(self_, qi, q, k, seed_, epoch)
            neg_calls.append((qi, q["id"], tuple(got)))
            return got
        with mock.patch.object(TE.Data, "sample_negatives", spy):
            r = TE.train_step(model, opt, sched, toks, data, list(range(6)), 1, torch.device("cpu"), a,
                              L.autocast(a, torch.device("cpu")), step=0)
        grads = {n: p.grad.clone() for n, p in model.named_parameters() if p.grad is not None}
        return r, grads, neg_calls


class LambdaZeroIsJ(AbsentWorld):
    """Behaviour 1: without --absent-dir, or at lambda 0, the step and the run are J's."""

    def test_the_config_without_absent_flags_carries_none_of_them(self):
        a, _ = self.args()
        cfg, sha = L.config_of(a)
        self.assertFalse(set(cfg) & set(L.OFF_DEFAULTS))
        # the same flags given at their off values change neither the config nor its sha256
        b, _ = self.args("--absent-weight", "0", "--select", "mrr", "--absent-tau", "0.05", "--absent-docs", "7",
                         "--absent-per-step", "8", "--mrr-band", "0.010")
        self.assertEqual(L.config_of(b), (cfg, sha))
        c, _ = self.absent_args(0.5)
        self.assertNotEqual(L.config_of(c)[1], sha)

    def test_result_json_without_absent_has_no_absent_block(self):
        ev = [("q1", "t1", 1.0), ("q2", "t2", 0.5)]
        self.assertNotIn("absent", L.result_json("jina", "n", [], 0, ev, ev, 1, 20))

    def test_lambda_zero_step_has_j_loss_and_gradients_and_forwards_no_absent_row(self):
        j, gj, nj = self.one_step(self.args()[0])
        a0 = self.absent_args(0)[0]
        with mock.patch.object(TE.Data, "absent_batch", side_effect=AssertionError("absent row forwarded")):
            z, gz, nz = self.one_step(a0)
        self.assertEqual(j, z)
        self.assertNotIn("abs", z)
        self.assertEqual(nj, nz)
        self.assertEqual(set(gj), set(gz))
        self.assertGreater(len(gj), 0)
        for n in gj:
            self.assertTrue(torch.equal(gj[n], gz[n]), n)

    def test_lambda_zero_run_trains_j_params_and_selects_by_mrr(self):
        a, argv = self.args(name="j")
        cj, rj, tj = self.run_main(a, argv)
        b, bargv = self.absent_args(0, name="abs-l0")
        cz, rz, tz = self.run_main(b, bargv)
        self.assertEqual((cj, cz), (0, 0))
        self.assertEqual(tj["lastParamsSha256"], tz["lastParamsSha256"])
        self.assertEqual([h["mrr"] for h in tj["history"]], [h["mrr"] for h in tz["history"]])
        self.assertEqual(rj["best"], rz["best"])
        self.assertEqual(rj["gain"], rz["gain"])
        self.assertNotIn("absent", rj)
        self.assertNotIn("absent", tj)
        self.assertNotIn("selection", tj)
        self.assertEqual(rz["absent"]["selection"], {"rule": "mrr"})
        mrrs = [h["mrr"] for h in tz["history"]]
        self.assertEqual(rz["best"]["epoch"], mrrs.index(max(mrrs)))


class OwnGenerators(AbsentWorld):
    """Behaviour 2: absent sampling never moves the positive batch or its hard negatives."""

    def test_positive_side_of_a_step_is_identical_with_and_without_absent_rows(self):
        z, _, nz = self.one_step(self.absent_args(0)[0])
        p, _, np_ = self.one_step(self.absent_args(2.0)[0])
        self.assertEqual(nz, np_)
        self.assertEqual(z["nce"], p["nce"])
        self.assertEqual(z["docs"], p["docs"])
        self.assertGreater(p["absDocs"], 0)
        self.assertAlmostEqual(p["loss"], p["nce"] + 2.0 * p["abs"], places=5)

    def test_absent_batch_is_the_epoch_permutation_of_its_own_generator(self):
        a = self.absent_args(1.0, "--absent-per-step", "3")[0]
        d = TE.Data(a)
        n = len(d.absent_train)
        for epoch in (1, 2):
            perm = np.random.default_rng([a.seed, epoch, 2]).permutation(n)
            for step in range(4):
                want = [int(perm[(step * 3 + j) % n]) for j in range(3)]
                got = d.absent_batch(step, epoch, a)
                self.assertEqual([i for i, _ in got], want)
                self.assertEqual([r for _, r in got], [d.absent_train[i] for i in want])

    def test_absent_docs_and_negatives_draw_from_their_stated_generators(self):
        keys = [f"k{i}" for i in range(12)]

        def draw(gen, k):
            rng = np.random.default_rng(gen)
            return [keys[i] for i in sorted(rng.choice(len(keys), size=k, replace=False).tolist())]
        for seed, epoch, i in ((1, 1, 0), (1, 2, 3), (7, 1, 5)):
            self.assertEqual(TE.Data.sample_absent_docs(None, i, {"candidates": keys}, 4, seed, epoch),
                             draw([seed, epoch, 1, i], 4))
            self.assertEqual(TE.Data.sample_negatives(None, i, {"negatives": keys}, 4, seed, epoch),
                             draw([seed, epoch, i], 4))
        self.assertEqual(TE.Data.sample_absent_docs(None, 0, {"candidates": keys[:3]}, 4, 1, 1), keys[:3])


class LoadAbsent(AbsentWorld):
    def test_drops_rows_without_text_and_dev_rows_of_repos_without_dev_nodes(self):
        d = TE.Data(self.absent_args(1.0)[0])
        ids = [r["id"] for r in d.absent_train]
        self.assertNotIn("abs-none", ids)
        self.assertIn("abs-go", ids)
        self.assertNotIn("abs-other", [r["id"] for r in d.absent_dev])
        self.assertEqual(d.absent_info["dropped"]["trainRowsWithoutCandidates"], 1)
        self.assertEqual(d.absent_info["dropped"]["devRowsWithoutNodes"], 1)
        self.assertEqual(len(d.absent_dev), 4)

    def test_refuses_a_file_whose_sha256_differs_from_the_manifest(self):
        bad = self.root / "absent-bad"
        bad.mkdir(exist_ok=True)
        for f in ("train.jsonl", "dev.jsonl", "manifest.json"):
            (bad / f).write_bytes((self.absent / f).read_bytes())
        with open(bad / "dev.jsonl", "a") as fh:
            fh.write(json.dumps({"id": "x", "repo": self.repo, "language": self.language, "text": "t",
                                 "target": "t"}) + "\n")
        a = self.args("--absent-dir", str(bad), "--absent-weight", "1")[0]
        with self.assertRaises(SystemExit) as cm:
            TE.Data(a)
        self.assertIn("sha256", str(cm.exception))


@unittest.skipIf(torch is None, "torch is not installed")
class AbsentTerm(unittest.TestCase):
    """Behaviour 3: L3 = mean over same-language pairs of softplus((s_abs - s_pos)/tau)*tau."""

    @staticmethod
    def sp(x):
        return math.log1p(math.exp(x))

    def term(self, s_abs, s_pos, la, lp, tau=0.05):
        return TE.absent_term(torch.tensor(s_abs, dtype=torch.float64), torch.tensor(s_pos, dtype=torch.float64),
                              la, lp, tau)

    def test_equals_a_hand_computation_on_a_two_by_two_example(self):
        tau = 0.05
        got = float(self.term([0.6, 0.2], [0.5, 0.7], ["rust", "go"], ["rust", "rust"], tau))
        want = (self.sp((0.6 - 0.5) / tau) * tau + self.sp((0.6 - 0.7) / tau) * tau) / 2
        self.assertAlmostEqual(got, want, places=10)
        both = float(self.term([0.6, 0.2], [0.5, 0.7], ["rust", "go"], ["rust", "go"], tau))
        self.assertAlmostEqual(both, (self.sp(0.1 / tau) * tau + self.sp(-0.5 / tau) * tau) / 2, places=10)

    def test_is_invariant_to_one_constant_added_to_every_cosine_of_the_batch(self):
        s_abs, s_pos = [0.61, 0.33, 0.47], [0.52, 0.71, 0.4, 0.66]
        la, lp = ["rust", "go", "rust"], ["rust", "rust", "go", "python"]
        base = float(self.term(s_abs, s_pos, la, lp))
        for c in (-0.3, 0.07, 0.25):
            shifted = float(self.term([x + c for x in s_abs], [x + c for x in s_pos], la, lp))
            self.assertAlmostEqual(shifted, base, places=10)

    def test_pairs_are_same_language_only(self):
        la, lp = ["rust", "go"], ["rust", "rust"]
        base = float(self.term([0.6, 0.2], [0.5, 0.7], la, lp))
        # the go row has no go positive: its score never enters the term
        self.assertEqual(float(self.term([0.6, 0.95], [0.5, 0.7], la, lp)), base)
        # a positive of a language without absent rows never enters it either
        three = float(self.term([0.6, 0.2], [0.5, 0.7, 0.99], la, lp + ["python"]))
        self.assertAlmostEqual(three, base, places=12)

    def test_no_pair_in_a_language_means_no_term(self):
        s_abs = torch.tensor([0.9, 0.8], dtype=torch.float64, requires_grad=True)
        s_pos = torch.tensor([0.1], dtype=torch.float64, requires_grad=True)
        v = TE.absent_term(s_abs, s_pos, ["go", "go"], ["rust"], 0.05)
        self.assertEqual(float(v), 0.0)
        v.backward()
        self.assertTrue(torch.equal(s_abs.grad, torch.zeros(2, dtype=torch.float64)))

    def test_gradient_descent_lowers_s_abs_and_raises_s_pos(self):
        s_abs = torch.tensor([0.6, 0.4], dtype=torch.float64, requires_grad=True)
        s_pos = torch.tensor([0.5, 0.7], dtype=torch.float64, requires_grad=True)
        TE.absent_term(s_abs, s_pos, ["rust", "rust"], ["rust", "rust"], 0.05).backward()
        self.assertTrue(bool((s_abs.grad > 0).all()))
        self.assertTrue(bool((s_pos.grad < 0).all()))


@unittest.skipIf(torch is None, "torch is not installed")
class AbsentScores(unittest.TestCase):
    """Behaviour 4: s_abs of row j is the max over row j's own block of documents."""

    def test_each_row_reads_only_its_own_candidates(self):
        av = torch.tensor([[1.0, 0.0], [0.0, 1.0]])
        # row 0's block: cos 0.2, 0.5; row 1's block: cos 0.1, 0.3, and a doc identical to row 0's vector
        adv = torch.tensor([[0.2, 0.0], [0.5, 0.1], [0.9, 0.1], [0.0, 0.3], [1.0, 0.0]])
        s = TE.absent_scores(av, adv, [2, 3])
        self.assertAlmostEqual(float(s[0]), 0.5, places=6)
        self.assertAlmostEqual(float(s[1]), 0.3, places=6)
        s2 = TE.absent_scores(av, adv, [3, 2])
        self.assertAlmostEqual(float(s2[0]), 0.9, places=6)
        self.assertAlmostEqual(float(s2[1]), 0.3, places=6)


@unittest.skipIf(torch is None, "torch is not installed")
class DevAbsent(unittest.TestCase):
    """Behaviour 5: an absent row's max cosine is over its own repo's dev nodes only."""

    def test_max_cosine_is_over_the_rows_own_repo(self):
        nodes = [{"repo": "a"}, {"repo": "a"}, {"repo": "b"}]
        nmat = np.array([[1.0, 0.0], [0.6, 0.8], [0.0, 1.0]])
        dev_q = [{"id": f"q{i}", "repo": "a", "language": "go"} for i in range(4)]
        qmat = np.array([[1.0, 0.0], [0.8, 0.6], [0.6, 0.8], [0.9, 0.436]])
        ev = [(f"q{i}", "t", 1.0) for i in range(4)]
        absent_dev = [{"id": "x", "repo": "a", "language": "go", "cluster": "c1"},
                      {"id": "y", "repo": "a", "language": "go", "cluster": "c2"}]
        # x points at the repo-b node (cos 1 there, 0.8 at most in its own repo)
        amat = np.array([[0.0, 1.0], [1.0, 0.0]])
        data = SimpleNamespace(dev_nodes=nodes, dev_q=dev_q, absent_dev=absent_dev)
        got = TE.dev_absent(qmat, nmat, amat, ev, data)
        tops = [1.0, 0.96, 0.92, max(0.9, 0.6 * 0.9 + 0.8 * 0.436)]
        floor = L.fit_floor(tops)
        self.assertEqual(got["floors"], {"go": floor})
        self.assertEqual([r[4] for r in got["indicators"]], [0.8, 1.0])
        self.assertEqual([r[3] for r in got["indicators"]], [int(0.8 >= floor), 1])


class Selection(AbsentWorld):
    """Behaviour 6 in a run and the S13 fix: a final --select absent run with no epoch in the
    MRR band exports J's best-MRR epoch and records inBand false; the go rule voids it."""

    def test_grid_select_absent_picks_the_rule_epoch_and_records_it(self):
        a, argv = self.absent_args(2.0, "--select", "absent")
        code, res, tr = self.run_main(a, argv)
        self.assertEqual(code, 0)
        hist = tr["history"]
        self.assertTrue(all("cwAbsent" in h for h in hist))
        sel = L.select_epoch(hist, "absent", 0.010, None)
        self.assertIsNotNone(sel)
        self.assertGreaterEqual(sel, 1)
        self.assertEqual(res["best"]["epoch"], sel)
        self.assertEqual(res["absent"]["selection"], {"rule": "absent", "band": 0.010, "ref": None, "inBand": True})
        self.assertEqual(tr["selection"], res["absent"]["selection"])
        self.assertEqual(res["absent"]["best"]["pooled"], hist[sel]["cwAbsent"])
        self.assertEqual(res["absent"]["base"]["pooled"], hist[0]["cwAbsent"])

    def test_final_out_of_band_exports_the_best_mrr_epoch_with_in_band_false(self):
        a, argv = self.absent_args(2.0, "--select", "absent", "--mrr-ref", "5.0", stage="final", name="oob")
        code, res, tr = self.run_main(a, argv)
        self.assertEqual(code, 0)
        self.assertTrue((Path(a.out) / "export.json").exists())
        sel = res["absent"]["selection"]
        self.assertIs(sel["inBand"], False)
        self.assertEqual((sel["rule"], sel["ref"], sel["band"]), ("absent", 5.0, 0.010))
        self.assertIn("fallback", sel)
        self.assertEqual(tr["selection"], sel)
        mrrs = [h["mrr"] for h in tr["history"]]
        self.assertEqual(res["best"]["epoch"], mrrs.index(max(mrrs)))
        # the exported params are the best-MRR epoch's of the same training: J's rule on the same run
        b, bargv = self.absent_args(2.0, stage="final", name="mrr")
        code_b, res_b, tr_b = self.run_main(b, bargv)
        self.assertEqual(tr_b["lastParamsSha256"], tr["lastParamsSha256"])
        self.assertEqual(res_b["best"]["epoch"], res["best"]["epoch"])
        self.assertEqual(tr_b["bestParamsSha256"], tr["bestParamsSha256"])
        # and the go rule reads it as void
        held = GR.selection_in_band(res)[1]
        self.assertFalse(held)


if __name__ == "__main__":
    unittest.main()
