"""Tests of the GM-737 QAT stage (docs/design/GM-737-cre-finetune.md section 5 and section 8,
behaviour 12; the QAT slice's N1-N7 and N9): qat_cre's fake quantisers against ORT's s7 file,
wrap / bypass / unwrap, the padding of fq_act, train_encoder.py --stage qat (argument checks,
the config, the start loss, kill + resume, the export, the S2 probe) and the parse side of
make_jobs.py's cre-qat step.

Tiny world and model: test_gm737_cre.build_world (a 2-layer random NomicBert under the pinned
cre name). No download; CPU only. The kill + resume test runs the trainer as separate
processes; everything else runs in-process.

Run: python -m unittest discover -s eval/training/gm730 -p 'test_gm737_qat.py'
"""

import contextlib
import io
import itertools
import json
import os
import shutil
import subprocess
import sys
import tempfile
import tomllib
import unittest
from pathlib import Path
from unittest import mock

import numpy as np

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import test_gm737_cre as C7  # noqa: E402

torch = C7.torch
if torch is not None:
    import make_jobs as MJ
    import qat_cre as QC
    import train_encoder as TE
    import trainlib as L

needs_stack = C7.needs_stack
needs_cre = C7.needs_cre
STOP, ETA_EXIT = 75, 76
RUN_NUMBER = itertools.count()
QAT_COMMON = ["--lr", "1e-4", "--batch", "8", "--seed", "737", "--threads", "1", "--max-len-query", "32",
              "--max-len-doc", "32", "--eval-batch", "16", "--ckpt-minutes", "60"]
# L.config_of(TE.parse(final argv))[1] before the qat stage existed: jina and gte-small at
# release-4.36.0, cre at 76212e1a (computed by running those trees, not typed)
FINAL_CONFIG_SHA = {
    "jina": "22b69471da468283a1d68c2c6afcf982b2fe1fa29bbfb1824b2675bed98c564b",
    "gte-small": "e739a3177337ac01ed2ef1a05b1e5d38329385bccaac613faad602f8ddcc24e3",
    "cre": "16db80adc63002198ad9fe27819f786afc4eb49d1007ea11c255d6f3382faf9b",
}


def padded_ids():
    """ids/mask of three rows; rows 1 and 2 padded (their masked positions hold arbitrary ids)."""
    g = torch.Generator().manual_seed(5)
    ids = torch.randint(4, 30, (3, 11), generator=g)
    mask = torch.ones_like(ids)
    mask[1, 7:] = 0
    mask[2, 3:] = 0
    return ids, mask


# ---------------------------------------------------------------------------- 12b: vs ORT
@needs_stack
class FakeQuantVsOrt(unittest.TestCase):
    """12b: fq_weight_s7 and fq_table_u8 equal the dequantised initializers of gm703's s7 file
    bit for bit, on a graph of one Gather table and one MatMul with constant weights."""

    @classmethod
    def setUpClass(cls):
        import onnx
        from onnx import TensorProto as TP, helper as H, numpy_helper as NH
        rng = np.random.default_rng(737)
        # B is [in, out]: a Linear weight is B.T, output channel = column of B
        B = rng.normal(size=(8, 5)).astype(np.float32)
        h = np.float32(1.0 / 64.0)  # half a step of a channel whose maxabs is 1 (s = 2 / 128)
        B[:, 0] = [1.0, -0.5, h, 3 * h, -h, -5 * h, 0.25, 0.0]           # +maxabs and half steps
        B[:, 1] = [-1.0, 0.5, -3 * h, 7 * h, 0.0, 0.125, -h, 0.75]        # -maxabs
        B[:, 2] = 0.0                                                    # all zero: scale 1
        T = rng.normal(size=(12, 8)).astype(np.float32)
        T[0, 0], T[1, 1] = 2.0, -1.0
        T = np.clip(T, -1.0, 2.0)                                        # max > -min: q 255.5 -> 255
        cls.B, cls.T = B, T
        g = H.make_graph([H.make_node("Gather", ["T", "ids"], ["e"]), H.make_node("MatMul", ["e", "B"], ["y"])], "g",
                         [H.make_tensor_value_info("ids", TP.INT64, [1, 3])],
                         [H.make_tensor_value_info("y", TP.FLOAT, [1, 3, 5])],
                         [NH.from_array(T, "T"), NH.from_array(B, "B")])
        cls.tmp = tempfile.TemporaryDirectory()
        cls.addClassCleanup(cls.tmp.cleanup)
        d = Path(cls.tmp.name)
        onnx.save(H.make_model(g, opset_imports=[H.make_opsetid("", 17)]), str(d / "f.onnx"))
        E = L.export_module().cre_module()
        E.quantize_int8(d / "f.onnx", d / "q.onnx")
        cls.init = {i.name: NH.to_array(i) for i in onnx.load(str(d / "q.onnx")).graph.initializer}

    def deq(self, name, axis=None):
        q = self.init[f"{name}_quantized"].astype(np.float32)
        s, zp = self.init[f"{name}_scale"], self.init[f"{name}_zero_point"].astype(np.float32)
        if axis is not None:
            s, zp = np.expand_dims(s, 0), np.expand_dims(zp, 0)
        return ((q - zp) * s).astype(np.float32)

    def test_the_s7_file_quantises_b_per_channel_int8_and_t_per_tensor_uint8(self):
        self.assertEqual(self.init["B_quantized"].dtype, np.int8)
        self.assertEqual(self.init["B_scale"].shape, (5,))
        self.assertEqual(self.init["T_quantized"].dtype, np.uint8)
        self.assertEqual(self.init["T_scale"].shape, ())
        self.assertEqual(int(self.init["T_quantized"].max()), 255)

    def test_fq_weight_s7_equals_orts_weights_bit_for_bit(self):
        ort = self.deq("B", axis=1)
        ours = QC.fq_weight_s7(torch.from_numpy(self.B.T.copy())).detach().numpy().T
        self.assertTrue(np.array_equal(ours, ort), np.abs(ours - ort).max())
        self.assertTrue(np.array_equal(ours[:, 2], np.zeros(8, np.float32)))

    def test_fq_table_u8_equals_orts_gather_table_bit_for_bit(self):
        ort = self.deq("T")
        ours = QC.fq_table_u8(torch.from_numpy(self.T.copy())).detach().numpy()
        self.assertTrue(np.array_equal(ours, ort), np.abs(ours - ort).max())


# ---------------------------------------------------------------------------- the tiny world
@needs_cre
class QatWorld(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.tmp = tempfile.TemporaryDirectory()
        cls.addClassCleanup(cls.tmp.cleanup)
        cls.root = Path(cls.tmp.name)
        cls.world = C7.build_world(cls.root)
        with mock.patch.dict(os.environ, cls.world.env()):
            model = L.export_module().load_torch("cre", C7.S.path_of("cre"))
            # the start weights differ from the snapshot's, as a fine-tuned model's do
            g = torch.Generator().manual_seed(9)
            with torch.no_grad():
                for p in model.parameters():
                    p.add_(0.01 * torch.randn(p.shape, generator=g))
            sd = L.trainable_state(model)
        from safetensors.torch import save_file
        cls.init_dir = cls.root / "init"
        cls.init_dir.mkdir()
        save_file({k: v.contiguous() for k, v in sd.items()}, str(cls.init_dir / "model.safetensors"))
        cls.init_sha = L.params_sha256(sd)

    def setUp(self):
        self.world.activate(self)
        env = mock.patch.dict(os.environ, {"GM737_INIT": str(self.init_dir)})
        env.start()
        self.addCleanup(env.stop)
        self.X = L.export_module()

    def out(self, *parts):
        return self.root / "runs" / f"{next(RUN_NUMBER)}" / Path(*parts)

    @classmethod
    def qat_argv(cls, out, *extra, steps=6):
        return (["--model", "cre", "--stage", "qat", "--init-weights", "$GM737_INIT/model.safetensors",
                 "--init-sha256", cls.init_sha, "--steps", str(steps), "--out", str(out)] + QAT_COMMON + list(extra))

    def tiny(self):
        return self.X.load_torch("cre", C7.S.path_of("cre"))

    def quiet(self):
        s = contextlib.ExitStack()
        s.enter_context(contextlib.redirect_stdout(io.StringIO()))
        s.enter_context(contextlib.redirect_stderr(io.StringIO()))
        return s

    def read(self, out, name):
        return json.loads((Path(out) / name).read_text())


# ---------------------------------------------------------------------------- 12a, N1, N2
class Wrapping(QatWorld):
    def test_bypassed_and_unwrapped_equal_the_plain_model_bit_for_bit(self):
        m = self.tiny()
        ids, mask = padded_ids()
        names = [n for n, _ in m.named_parameters()]
        objs = [p for _, p in m.named_parameters()]
        sha = L.params_sha256(L.trainable_state(m))
        with torch.no_grad():
            h0 = m(input_ids=ids, attention_mask=mask).last_hidden_state
            QC.wrap(m)
            self.assertEqual([n for n, _ in m.named_parameters()], names)
            self.assertTrue(all(a is b for a, b in zip(objs, (p for _, p in m.named_parameters()))))
            self.assertEqual(L.params_sha256(L.trainable_state(m)), sha)
            with QC.bypass(m):
                h1 = m(input_ids=ids, attention_mask=mask).last_hidden_state
            hq = m(input_ids=ids, attention_mask=mask).last_hidden_state
            QC.enabled(m, False)
            h2 = m(input_ids=ids, attention_mask=mask).last_hidden_state
            QC.enabled(m, True)
            QC.unwrap(m)
            h3 = m(input_ids=ids, attention_mask=mask).last_hidden_state
        self.assertTrue(torch.equal(h0, h1))
        self.assertTrue(torch.equal(h0, h2))
        self.assertTrue(torch.equal(h0, h3))
        self.assertFalse(torch.equal(h0, hq), "fake quant on changes the output")
        self.assertEqual([n for n, _ in m.named_parameters()], names)
        self.assertFalse(QC.is_wrapped(m))

    def test_targets_are_five_linears_per_layer_and_two_tables(self):
        import transformers
        m = self.tiny()
        lin, tab = QC.targets(m)
        self.assertEqual((len(lin), len(tab)), (10, 2))
        self.assertEqual(lin[:5], [f"encoder.layers.0.{s}" for s in
                                   ("attn.Wqkv", "attn.out_proj", "mlp.fc11", "mlp.fc12", "mlp.fc2")])
        self.assertEqual(tab, ["embeddings.word_embeddings", "embeddings.token_type_embeddings"])
        cfg = transformers.AutoConfig.from_pretrained(str(C7.S.path_of("cre")), trust_remote_code=True)
        cfg.n_layer = 12
        big = transformers.AutoModel.from_config(cfg, trust_remote_code=True, add_pooling_layer=False)
        lin, tab = QC.targets(big)
        self.assertEqual((len(lin), len(tab)), (60, 2))
        QC.wrap(big)
        n_fq = sum(isinstance(x, QC.FakeQuantLinear) for x in big.modules())
        n_fe = sum(isinstance(x, QC.FakeQuantEmbedding) for x in big.modules())
        self.assertEqual((n_fq, n_fe), (60, 2))

    def test_wrap_refuses_a_wrapped_model_and_a_target_of_the_wrong_type(self):
        m = QC.wrap(self.tiny())
        with self.assertRaises(RuntimeError):
            QC.wrap(m)
        m2 = self.tiny()
        m2.encoder.layers[1].mlp.fc2 = torch.nn.Identity()
        with self.assertRaises(RuntimeError):
            QC.wrap(m2)
        m3 = self.tiny()
        m3.embeddings.token_type_embeddings = torch.nn.Linear(2, 2)
        with self.assertRaises(RuntimeError):
            QC.wrap(m3)

    def cls_padded_vs_alone(self, m):
        ids, mask = padded_ids()
        with torch.no_grad():
            hp = m(input_ids=ids, attention_mask=mask).last_hidden_state
            diffs = []
            for row in (1, 2):
                n = int(mask[row].sum())
                ha = m(input_ids=ids[row:row + 1, :n], attention_mask=mask[row:row + 1, :n]).last_hidden_state
                diffs.append(float((hp[row, 0] - ha[0, 0]).abs().max()))
        return max(diffs), float(hp[:, 0].abs().max())

    def test_with_fake_quant_on_a_padded_row_equals_the_text_run_alone(self):
        m = QC.wrap(self.tiny())
        d, mag = self.cls_padded_vs_alone(m)
        self.assertLessEqual(d, 1e-4 * max(1.0, mag), (d, mag))
        # the check can tell: without the mask the padded positions widen each row's range
        with mock.patch.object(QC.Q._State, "seq_mask", lambda self, x: None):
            d_nomask, _ = self.cls_padded_vs_alone(m)
        self.assertGreater(d_nomask, 10 * 1e-4 * max(1.0, mag), (d_nomask, d))


# ---------------------------------------------------------------------------- N3, N4, N7
class QatArgs(QatWorld):
    def assert_parse_error(self, argv):
        with self.assertRaises(SystemExit) as cm, self.quiet():
            TE.parse(argv)
        self.assertEqual(cm.exception.code, 2, argv)

    def test_stage_qat_refuses_other_models_bf16_controls_lora_absent_and_missing_args(self):
        base = self.qat_argv("x")
        TE.parse(base)
        i_model = base.index("cre")
        self.assert_parse_error(base[:i_model] + ["jina"] + base[i_model + 1:])
        for extra in (["--bf16"], ["--control", "shuffled"], ["--mode", "lora"], ["--absent-dir", "x"]):
            self.assert_parse_error(base + extra)
        for flag in ("--init-weights", "--init-sha256", "--steps"):
            i = base.index(flag)
            self.assert_parse_error(base[:i] + base[i + 2:])
        i = base.index("--steps")
        self.assert_parse_error(base[:i + 1] + ["0"] + base[i + 2:])

    def test_a_wrong_init_sha256_is_refused_before_training(self):
        out = self.out("qat")
        argv = self.qat_argv(out)
        argv[argv.index(self.init_sha)] = "0" * 64
        with self.assertRaises(SystemExit) as cm, self.quiet():
            TE.main(argv)
        self.assertIn("--init-sha256", str(cm.exception.code))
        self.assertFalse((out / "checkpoint.pt").exists())
        self.assertFalse((out / "train.json").exists())

    def test_grid_and_final_configs_are_unchanged_by_the_qat_stage(self):
        for model in ("jina", "gte-small", "cre"):
            grid = TE.parse(C7.grid_argv(model))
            self.assertEqual(L.config_of(grid)[1], C7.RELEASE_CONFIG_SHA[model], model)
            final = TE.parse(["--model", model, "--stage", "final", "--out", "x"] + C7.HYPER + C7.ENC)
            self.assertEqual(L.config_of(final)[1], FINAL_CONFIG_SHA[model], model)
            for k in ("init_weights", "init_sha256", "steps"):
                self.assertFalse(hasattr(grid, k) or hasattr(final, k), (model, k))

    def test_the_qat_config_holds_the_unexpanded_init_path_sha_and_steps_not_export_minutes(self):
        a = TE.parse(self.qat_argv("x", "--export-minutes", "12"))
        cfg = L.config_of(a)[0]
        self.assertEqual(cfg["init_weights"], "$GM737_INIT/model.safetensors")
        self.assertEqual(cfg["init_sha256"], self.init_sha)
        self.assertEqual(cfg["steps"], 6)
        self.assertNotIn("export_minutes", cfg)
        self.assertEqual(a.export_minutes, 12.0)
        b = TE.parse(self.qat_argv("x", "--export-minutes", "30"))
        self.assertEqual(L.config_of(a), L.config_of(b))
        self.assertEqual(TE.expand_path(a.init_weights, "--init-weights"), self.init_dir / "model.safetensors")

    def test_every_make_jobs_cre_qat_step_parses_as_stage_qat(self):
        run = self.out("gm737-cre-final-x")
        final = run / "out" / "final"
        (final / "weights").mkdir(parents=True)
        shutil.copyfile(self.init_dir / "model.safetensors", final / "weights" / "model.safetensors")
        (final / "train.json").write_text(json.dumps({"bestParamsSha256": self.init_sha}))
        for fam in MJ.FAMILIES:
            job = tomllib.loads(MJ.cre_qat_job(run, family=fam))
            self.assertEqual(len(job["steps"]), 1)
            a = TE.parse(job["steps"][0]["args"] + ["--out", "x"])
            self.assertEqual((a.stage, a.model, a.steps, a.batch, a.seed, a.lr),
                             ("qat", "cre", MJ.CRE_QAT_STEPS, 32, 737, 1e-5), fam)
            self.assertEqual(a.init_sha256, self.init_sha)
            self.assertEqual(a.init_weights, "$GM737_INIT/model.safetensors")
            self.assertFalse(a.bf16)


# ---------------------------------------------------------------------------- 12c, N6
def plant_qat_export(case):
    """export_dir with one weight row of onnx-fp32/model.onnx scaled 100x."""
    X = L.export_module()
    real = X.export_dir

    def planted(torch_model, model, out_dir, snap_dir=None):
        files = real(torch_model, model, out_dir, snap_dir)
        X.plant_row(Path(out_dir) / "model.onnx", Path(out_dir) / "model.onnx", 100.0)
        return files
    p = mock.patch.object(X, "export_dir", planted)
    p.start()
    case.addCleanup(p.stop)


class QatRun(QatWorld):
    """One uninterrupted in-process qat run of 6 steps, shared by the tests."""

    @classmethod
    def setUpClass(cls):
        super().setUpClass()
        cls.run_out = cls.root / "runs" / "main" / "qat"
        env = {**cls.world.env(), "GM737_INIT": str(cls.init_dir)}
        with mock.patch.dict(os.environ, env), mock.patch.object(C7.GF.W, "VARIANT", C7.GF.FX.VARIANT), \
                contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
            cls.code = TE.main(cls.qat_argv(cls.run_out))
        cls.train = json.loads((cls.run_out / "train.json").read_text())
        cls.export = json.loads((cls.run_out / "export.json").read_text())

    def test_the_start_loss_is_zero_bypassed_and_positive_with_fake_quant(self):
        s = self.train["startLoss"]
        self.assertLessEqual(s["plain"], 1e-6)
        self.assertGreater(s["fakeQuant"], 1e-6)
        self.assertEqual(self.train["initParamsSha256"], self.init_sha)
        self.assertEqual(self.train["steps"], 6)

    def test_the_export_is_the_last_params_fp32_with_a_qat_block_and_no_int8(self):
        self.assertEqual(self.code, 0)
        w = self.export["weights"]
        self.assertEqual(w["paramsSha256"], self.train["lastParamsSha256"])
        self.assertNotEqual(w["paramsSha256"], self.init_sha)
        self.assertEqual(w["sha256"], C7.sha256_file(self.run_out / "weights" / "model.safetensors"))
        d = self.run_out / "onnx-fp32"
        self.assertEqual(sorted(p.name for p in d.iterdir()), ["EXPORT.json", "config.json", "model.onnx", "tokenizer.json"])
        ex = json.loads((d / "EXPORT.json").read_text())
        self.assertEqual(ex["qat"]["initParamsSha256"], self.init_sha)
        self.assertEqual(ex["qat"]["paramsSha256"], self.train["lastParamsSha256"])
        self.assertEqual(ex["qat"]["steps"], 6)
        self.assertEqual(ex["model_onnx_sha256"], C7.sha256_file(d / "model.onnx"))
        self.assertFalse((self.run_out / "onnx-int8").exists())
        self.assertFalse((self.run_out / "result.json").exists())
        self.assertTrue(self.export["cp"]["pass"])
        self.assertEqual(self.export["cp"]["pooling"], "cls")

    def test_the_exported_onnx_is_the_unwrapped_model(self):
        from safetensors.torch import load_file
        m = self.tiny()
        L.load_trainable(m, load_file(str(self.run_out / "weights" / "model.safetensors")))
        sess = self.X.ort_session(self.run_out / "onnx-fp32" / "model.onnx")
        ids, mask = padded_ids()
        with torch.no_grad():
            t = m(input_ids=ids, attention_mask=mask).last_hidden_state[:, 0].numpy()
        o = sess.run(None, {"input_ids": ids.numpy(), "attention_mask": mask.numpy()})[0][:, 0]
        np.testing.assert_allclose(o, t, atol=1e-5)

    def test_gm736_recipe_accepts_the_qat_fp32_dir(self):
        R = TE.recipe_module()
        work = self.out("m9")
        with self.quiet():
            rc = R.main(["--sweep", "0.7", "--weights", "s7", "--limit", "4", "--fp32-dir", str(self.run_out / "onnx-fp32"),
                         "--models", str(work / "models"), "--work", str(work / "work")])
        self.assertEqual(rc, 0)

    def test_the_exit_status_follows_c_p(self):
        plant_qat_export(self)
        out = self.out("qat")
        with self.quiet():
            code = TE.main(self.qat_argv(out))
        self.assertEqual(code, 1)
        self.assertFalse(self.read(out, "export.json")["cp"]["pass"])


# ---------------------------------------------------------------------------- N9
class QatProbe(QatWorld):
    def exit_of(self, *extra):
        with self.assertRaises(SystemExit) as cm, self.quiet():
            TE.main(self.qat_argv(self.out("qat"), "--stop-after-steps", "5", *extra))
        return cm.exception.code

    def test_the_probe_adds_elapsed_time_and_export_minutes_to_the_job_eta(self):
        self.assertEqual(self.exit_of("--eta-limit-minutes", "30", "--export-minutes", "36"), ETA_EXIT)
        self.assertEqual(self.exit_of("--eta-limit-minutes", "30", "--export-minutes", "1"), STOP)
        self.assertEqual(self.exit_of("--eta-limit-minutes", "0.001", "--export-minutes", "0"), ETA_EXIT)


# ---------------------------------------------------------------------------- N5
class QatResume(QatWorld):
    def spawn(self, argv, expect):
        env = self.world.child_env()
        env.update(GM737_INIT=str(self.init_dir), HF_HUB_OFFLINE="1")
        r = subprocess.run([sys.executable, str(HERE / "train_encoder.py")] + argv, env=env, capture_output=True,
                           text=True, timeout=900)
        self.assertEqual(r.returncode, expect, r.stdout[-2000:] + r.stderr[-3000:])
        return r

    def test_kill_and_resume_ends_with_the_uninterrupted_params_and_a_teacher_per_process(self):
        a, b = self.out("a", "qat"), self.out("b", "qat")
        self.spawn(self.qat_argv(a), 0)
        self.spawn(self.qat_argv(b, "--stop-after-steps", "3"), STOP)
        self.assertTrue((b / "checkpoint.pt").exists())
        self.assertFalse((b / "train.json").exists())
        r = self.spawn(self.qat_argv(b), 0)
        self.assertIn("resumed at step 3", r.stdout + r.stderr)
        ta, tb = self.read(a, "train.json"), self.read(b, "train.json")
        self.assertEqual(ta["lastParamsSha256"], tb["lastParamsSha256"])
        self.assertEqual(ta["startLoss"], tb["startLoss"])
        self.assertEqual(len(ta["teacherSha256"]), 1)
        self.assertEqual(len(tb["teacherSha256"]), 2)
        self.assertEqual(set(tb["teacherSha256"]), set(ta["teacherSha256"]))
        self.assertEqual(ta["lossByTenth"], tb["lossByTenth"])


if __name__ == "__main__":
    unittest.main()
