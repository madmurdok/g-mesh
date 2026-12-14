"""recipe.py options added for GM-737 (docs/design/GM-737-cre-finetune.md section 5, Q3):
`--export --plain` (the s7 recipe without smoothing) and `--ref-fp32-dir` (the fp32 the int8
is compared with, while --fp32-dir stays the model that is calibrated and quantised).

Run: <gm703 venv>/bin/python -m unittest discover -s eval/embedding/gm736 -p 'test_gm736_*.py'

Uses test_gm736_recipe.py's 2-layer NomicBERT fixture (skipped without the pinned code in
the local HF cache or the CRE tokenizer).
"""

import argparse
import contextlib
import io
import json
import shutil
import sys
import unittest
from pathlib import Path
from unittest import mock

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import test_gm736_recipe as T  # noqa: E402  (its imports skip the module outside the gm703 venv)

np, onnx, E, P, R, S = T.np, T.onnx, T.E, T.P, T.R, T.S


def setUpModule():
    # test_gm736_recipe's tearDownModule may have removed the shared fixture's dir already
    if "tmp" in T._FIX and not T._FIX["tmp"].exists():
        T._FIX.clear()


def tearDownModule():
    T.tearDownModule()


class Plain(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        f = T.fixture()
        cls.f = f
        cls.models = f["tmp"] / "plain"
        assert T.recipe_main("--export", "--plain", "--weights", "s7", work=f["tmp"] / "plain-work",
                             models=cls.models) == 0
        cls.q = R.model_dir(cls.models, "s7") / "model.onnx"
        cls.rec = json.loads((R.model_dir(cls.models, "s7") / "EXPORT.json").read_text())

    def test_the_record_is_the_dynamic_recipe_without_smoothing(self):
        r = self.rec
        self.assertEqual((r["recipe"], r["alpha"], r["smoothing_sha256"], r["mul_nodes"], r["excluded"]),
                         ("dynamic", None, None, 0, []))
        self.assertEqual((r["precision"], r["weights"]), ("int8", "s7"))
        self.assertEqual(r["fp32_model_onnx_sha256"], E.sha256(self.f["fp32"]))
        self.assertEqual(r["model_onnx_sha256"], E.sha256(self.q))

    def test_the_file_is_the_plain_s7_quantisation_of_the_fp32(self):
        g = onnx.load(str(self.q))
        self.assertEqual(sum(n.name.endswith("_sq_mul") for n in g.graph.node), 0)
        self.assertTrue(E.int8_fingerprint(self.q, weights="s7")["ok"])
        direct = self.f["tmp"] / "plain-direct.onnx"
        S.quantize(self.f["fp32"], direct, "s7")
        self.assertEqual(E.sha256(direct), E.sha256(self.q))

    def test_plain_without_export_or_with_alpha_is_a_usage_error(self):
        for args in (("--sweep", "0.5", "--plain"), ("--export", "--plain", "--alpha", "0.5")):
            with self.subTest(args=args), self.assertRaises(SystemExit) as cm, \
                    contextlib.redirect_stderr(io.StringIO()):
                T.recipe_main(*args, "--weights", "s7", work=self.f["tmp"] / "w", models=self.f["tmp"] / "m")
            self.assertEqual(cm.exception.code, 2)

    def test_export_without_plain_still_needs_alpha(self):
        with self.assertRaises(SystemExit) as cm, contextlib.redirect_stderr(io.StringIO()):
            T.recipe_main("--export", "--weights", "s7", work=self.f["tmp"] / "w", models=self.f["tmp"] / "m")
        self.assertEqual(cm.exception.code, 2)


class RefFp32(unittest.TestCase):
    """The reference vectors (selection sample, gate) come from --ref-fp32-dir; calibration from
    --fp32-dir."""

    @classmethod
    def setUpClass(cls):
        f = T.fixture()
        cls.f = f
        # a second "fp32" whose bytes differ: the plain int8 of the fixture stands in for it
        cls.ref_dir = f["tmp"] / "ref-fp32"
        cls.ref_dir.mkdir(exist_ok=True)
        S.quantize(f["fp32"], cls.ref_dir / "model.onnx", "s7")
        shutil.copyfile(f["fp32_dir"] / "tokenizer.json", cls.ref_dir / "tokenizer.json")

    def ctx(self, ref, work):
        a = argparse.Namespace(fp32_dir=self.f["fp32_dir"], ref_fp32_dir=ref, work=work, calib=self.f["calib"],
                               select=self.f["calib"], limit=None)
        return R.Ctx(a)

    def test_selection_vectors_come_from_the_reference_and_are_cached_under_its_sha(self):
        seen = []

        def cls_vectors(sess, ids):
            seen.append(sess)
            return [np.ones(E.HIDDEN) for _ in ids]

        work = self.f["tmp"] / "ref-work"
        with mock.patch.object(P, "session", side_effect=lambda p: Path(p)), \
                mock.patch.object(P, "cls_vectors", side_effect=cls_vectors):
            c = self.ctx(self.ref_dir, work)
            c.select()
        ref = self.ref_dir / "model.onnx"
        self.assertEqual(seen, [ref])
        self.assertEqual(c.common()["ref_fp32_model_onnx_sha256"], E.sha256(ref))
        self.assertEqual(c.common()["fp32_model_onnx_sha256"], E.sha256(self.f["fp32"]))
        self.assertEqual(len(list(work.glob(f"fp32-select-{E.sha256(ref)[:16]}-*.npy"))), 1)

    def test_without_a_distinct_reference_the_outputs_are_gm736s(self):
        for ref in (None, self.f["fp32_dir"]):
            c = self.ctx(ref, self.f["tmp"] / "ref-work-same")
            self.assertEqual(c.ref.resolve(), self.f["fp32"].resolve())
            self.assertNotIn("ref_fp32_model_onnx_sha256", c.common())

    def test_calibration_stays_on_fp32_dir(self):
        seen = []
        with mock.patch.object(S, "collect_absmax", side_effect=lambda p, ids: seen.append(Path(p)) or {}):
            self.ctx(self.ref_dir, self.f["tmp"] / "ref-work-cal").absmax()
        self.assertEqual(seen, [self.f["fp32"]])

    def test_the_gate_compares_with_the_reference(self):
        f = self.f
        models = f["tmp"] / "ref-gate"
        assert T.recipe_main("--export", "--plain", "--weights", "s7", work=f["tmp"] / "ref-gate-work",
                             models=models) == 0
        e0, w = np.zeros(E.HIDDEN), np.zeros(E.HIDDEN)
        e0[0], w[2] = 1.0, 1.0
        v = np.zeros(E.HIDDEN)
        v[:2] = [0.995, np.sqrt(1 - 0.995 ** 2)]
        ref = self.ref_dir / "model.onnx"

        def cls_vectors(sess, ids):
            # reference -> e0; the quantised model's own fp32 -> w (orthogonal to the int8's v)
            return [e0 if sess == ref else (w if sess == f["fp32"] else v) for _ in ids]

        with mock.patch.object(P, "session", side_effect=lambda p: Path(p)), \
                mock.patch.object(P, "cls_vectors", side_effect=cls_vectors), \
                mock.patch.object(P, "mean_vectors", side_effect=lambda s, ids: [e0 for _ in ids]), \
                contextlib.redirect_stdout(io.StringIO()):
            rc = R.main(["--gate", "--weights", "s7", "--fp32-dir", str(f["fp32_dir"]), "--ref-fp32-dir",
                         str(self.ref_dir), "--models", str(models), "--work", str(f["tmp"] / "ref-gate-work"),
                         "--calib", str(f["calib"]), "--select", str(f["calib"]), "--limit", "5",
                         "--jina-fp32", str(f["jina"]), "--jina-int8", str(f["jina"])])
        rep = json.loads((f["tmp"] / "ref-gate-work" / "gate-s7-limit5.json").read_text())
        self.assertEqual(rc, 0, rep)
        self.assertAlmostEqual(rep["Q-D"]["coderankembed"]["median"], 0.995, places=6)


if __name__ == "__main__":
    unittest.main()
