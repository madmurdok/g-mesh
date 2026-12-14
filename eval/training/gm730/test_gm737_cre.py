"""Tests of route cre (CodeRankEmbed) in train_encoder.py and export.py
(docs/design/GM-737-cre-finetune.md section 8, behaviours 1-6 and 9; the trainer slice's N7, N8,
11-13; the S2 probe of a cre final): jina/gte unchanged, CLS pooling, the query prefix once,
NomicBert's encoder layers, the cre export and C-P, Q0 (R1 int8 at alpha 0.7 s7, C-P2 a signal
only, the saved weights), the custom-code check.

The tiny world is gm730_fixture.World plus a 2-layer random NomicBert snapshot under the pinned
cre name (`write_cre_snapshot`): the two pinned code files and config.json come from the real
snapshot (skipped without it, or without einops), the config shrunk. No download; CPU only.

Run: python -m unittest discover -s eval/training/gm730 -p 'test_gm737_cre.py'
"""

import contextlib
import hashlib
import io
import itertools
import json
import os
import shutil
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

import numpy as np

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
sys.path.insert(0, str(HERE.parents[1] / "embedding"))
import gm730_fixture as GF  # noqa: E402
import snapshots as S  # noqa: E402

try:
    import einops  # noqa: F401
    import onnx  # noqa: F401
    import onnxruntime  # noqa: F401
    import peft  # noqa: F401
    import safetensors  # noqa: F401
    import tokenizers  # noqa: F401
    import torch
    import transformers
    import train_encoder as TE
    import trainlib as L
except ImportError:  # pragma: no cover
    torch = None

# the real cre snapshot (code files and config), resolved before any test changes GM730_HF
REAL_CRE = S.path_of("cre")
CODE_FILES = ("modeling_hf_nomic_bert.py", "configuration_hf_nomic_bert.py")
HAVE_CODE = all((REAL_CRE / f).exists() for f in CODE_FILES + ("config.json",))
needs_stack = unittest.skipIf(torch is None, "torch, transformers, peft, onnx, onnxruntime or einops is not installed "
                                             "(GM-730 venv with the einops pin)")
needs_cre = unittest.skipIf(torch is None or not HAVE_CODE, f"no pinned CodeRankEmbed code at {REAL_CRE}")
ENC = ["--lr", "1e-3", "--epochs", "2", "--batch", "6", "--seed", "1", "--resamples", "50", "--eval-batch", "16",
       "--ckpt-minutes", "60", "--threads", "1", "--docs-per-query", "4", "--max-len-query", "32", "--max-len-doc", "32"]
HYPER = ["--tau", "0.05", "--alpha", "0"]
# The tiny NomicBert: 2 layers of width 32; vocab_size >= 2000 because gm703's export traces
# token ids in [1000, 2000); initializer_range 0.5 so that a 10% change of one weight row moves
# the CLS vector beyond C-P's 1e-4 (at the default 0.02 even a 100x row stays near it).
TINY_CRE = {"n_layer": 2, "n_embd": 32, "n_head": 2, "n_inner": 64, "vocab_size": 2048, "initializer_range": 0.5}
PLANT = 1.1
STOP, ETA_EXIT = 75, 76
CALIB = HERE.parents[1] / "embedding" / "gm736" / "calib_sample.jsonl"
RUN_NUMBER = itertools.count()

# Pinned from release-4.36.0 (before GM-737) on this world and these seeds; computed by running
# `step_fingerprint` against `git archive release-4.36.0 eval` with the GM-730 venv.
RELEASE_FINGERPRINT = {}  # filled below the helper
# L.config_of(TE.parse(grid argv))[1] at release-4.36.0 (jina, gte) and at 76212e1a (cre,
# before --stage qat existed).
RELEASE_CONFIG_SHA = {}


def sha256_file(p):
    return hashlib.sha256(Path(p).read_bytes()).hexdigest()


def write_cre_snapshot(world, seed=737):
    """A random 2-layer NomicBert under snapshots.path_of("cre") of the world's env: the pinned
    code files and the real config.json (shrunk by TINY_CRE), the world's word-level tokenizer
    (copied from its jina snapshot, which must exist)."""
    dst = S.path_of("cre")
    dst.mkdir(parents=True, exist_ok=True)
    for f in CODE_FILES:
        shutil.copyfile(REAL_CRE / f, dst / f)
    cfg = json.loads((REAL_CRE / "config.json").read_text())
    cfg.update(TINY_CRE)
    (dst / "config.json").write_text(json.dumps(cfg, indent=1))
    shutil.copyfile(S.path_of("jina") / "tokenizer.json", dst / "tokenizer.json")
    c = transformers.AutoConfig.from_pretrained(str(dst), trust_remote_code=True)
    torch.manual_seed(seed)
    m = transformers.AutoModel.from_config(c, trust_remote_code=True, add_pooling_layer=False)
    m.save_pretrained(str(dst))
    return dst


def build_world(root):
    """World with windows, teacher and the jina, gte-small and tiny cre snapshots."""
    world = GF.World(Path(root) / "w")
    with mock.patch.dict(os.environ, world.env()), mock.patch.object(GF.W, "VARIANT", GF.FX.VARIANT):
        splits = world.write_splits()
        world.write_teacher(splits)
        world.write_snapshots(names=("jina", "gte-small"))
        write_cre_snapshot(world)
    return world


def step_fingerprint(TE, L, torch, model, out):
    """{step, grads, ranks}: one train_step of `model` from its snapshot (eval mode, lr 0, fixed
    batch) and the dev ranks of the same model; sha256 of the gradients and the ranks."""
    import contextlib as _c
    import hashlib as _h
    import json as _j
    argv = ["--model", model, "--stage", "grid", "--out", str(out), "--tau", "0.05", "--alpha", "0",
            "--lr", "1e-3", "--epochs", "2", "--batch", "6", "--seed", "1", "--resamples", "50", "--eval-batch", "16",
            "--ckpt-minutes", "60", "--threads", "1", "--docs-per-query", "4", "--max-len-query", "32",
            "--max-len-doc", "32"]
    a = TE.parse(argv)
    cpu = L.setup_torch(a)
    data = TE.Data(a)
    snap = L.S.path_of(TE.MODELS[model][1])
    toks = (L.tokenizer(snap, 32), L.tokenizer(snap, 32))
    torch.manual_seed(0)
    m = TE.load_model(model, a, cpu)
    m.eval()
    opt = torch.optim.AdamW(m.parameters(), lr=0.0)
    sched = torch.optim.lr_scheduler.LambdaLR(opt, lambda s: 1.0)
    r = TE.train_step(m, opt, sched, toks, data, list(range(6)), 1, cpu, a, L.autocast(a, cpu), step=0)
    h = _h.sha256()
    for n, p in m.named_parameters():
        if p.grad is not None:
            h.update(n.encode())
            h.update(p.grad.detach().cpu().numpy().astype("<f4").tobytes())
    ranks = TE.dev_eval(m, toks, data, cpu, a)
    with _c.suppress(TypeError):
        ranks = [list(x) for x in ranks]
    return {"step": _j.dumps(r, sort_keys=True, default=repr), "grads": h.hexdigest(),
            "ranks": _h.sha256(_j.dumps(ranks).encode()).hexdigest()}


RELEASE_FINGERPRINT.update({
    'jina': {
        'step': '{"docs": 8, "kl": null, "loss": 0.339038223028183, "nce": 0.339038223028183}',
        'grads': '70fe0f05e94939ff45fcc6b797b6621a0a5fbad28296acf97f462b3674d3dd43',
        'ranks': '6febebd2e29f758de51a5cd997236236ac16313748c0f2d1f243dc1853556ec2',
    },
    'gte-small': {
        'step': '{"docs": 8, "kl": null, "loss": 0.339038223028183, "nce": 0.339038223028183}',
        'grads': '70fe0f05e94939ff45fcc6b797b6621a0a5fbad28296acf97f462b3674d3dd43',
        'ranks': '6febebd2e29f758de51a5cd997236236ac16313748c0f2d1f243dc1853556ec2',
    },
})
RELEASE_CONFIG_SHA.update({
    'jina': '41f4641c24ea72937b5818878bbf18bf605685e707665a04094ff1ee48628772',
    'gte-small': '079427359fcc31b32d521f195ec136e1c6bc4148ebd332e1a9a6a2963ab00e78',
    'cre': '2cdcf768ac5da45468f2c2516994eb2ff9273236a7036a2612ce650059096865',
})


def grid_argv(model, out="x"):
    return ["--model", model, "--stage", "grid", "--out", out] + HYPER + ENC


@needs_cre
class CreWorld(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.tmp = tempfile.TemporaryDirectory()
        cls.addClassCleanup(cls.tmp.cleanup)
        cls.root = Path(cls.tmp.name)
        cls.world = build_world(cls.root)

    def setUp(self):
        self.world.activate(self)
        self.X = L.export_module()
        self.E = self.X.cre_module()

    def out(self, *parts):
        return self.root / "runs" / f"{next(RUN_NUMBER)}" / Path(*parts)

    def parse(self, model, *extra, stage="grid", out=None):
        out = out or self.out("step")
        return TE.parse(["--model", model, "--stage", stage, "--out", str(out)] + HYPER + ENC + list(extra))

    def read(self, out, name):
        return json.loads((Path(out) / name).read_text())

    def tiny(self):
        return self.X.load_torch("cre", S.path_of("cre"))

    def quiet(self):
        s = contextlib.ExitStack()
        s.enter_context(contextlib.redirect_stdout(io.StringIO()))
        s.enter_context(contextlib.redirect_stderr(io.StringIO()))
        return s


class JinaAndGteUnchanged(CreWorld):
    """Behaviour 1: --model jina and gte-small step, gradients, dev ranks and config are release-4.36.0's."""

    def test_jina_and_gte_step_gradients_and_dev_ranks_equal_the_release(self):
        for model in ("jina", "gte-small"):
            with self.subTest(model=model), self.quiet():
                got = step_fingerprint(TE, L, torch, model, self.out("fp"))
            self.assertEqual(got, RELEASE_FINGERPRINT[model], model)

    def test_jina_and_gte_grid_config_sha256_equal_the_release(self):
        for model in ("jina", "gte-small"):
            self.assertEqual(L.config_of(TE.parse(grid_argv(model)))[1], RELEASE_CONFIG_SHA[model], model)

    def test_jina_and_gte_are_mean_pooled_without_a_prefix(self):
        for model in ("jina", "gte-small"):
            self.assertEqual(TE.pooling_of(model), "mean")
            self.assertEqual(TE.query_prefix(model), "")

    def test_gte_c_p_has_no_pooling_key(self):
        model = self.X.load_torch("gte", S.path_of("gte-small"))
        d = self.out("gte-fp32")
        self.X.export_dir(model, "gte", d, S.path_of("gte-small"))
        res = self.X.parity_embed(model, "gte", d / "model.onnx", self.X.tokenizer(S.path_of("gte-small"), 32),
                                  ["f1 src f2", "f3"])
        self.assertTrue(res["pass"])
        self.assertNotIn("pooling", res)


class FakeOut:
    def __init__(self, h):
        self.last_hidden_state = h


class HandModel:
    """A model whose last hidden state is fixed: CLS (1, 0), the masked mean (1/3, 2/3)."""

    def __init__(self):
        self.h = torch.tensor([[[1.0, 0.0], [0.0, 1.0], [0.0, 1.0], [5.0, 5.0]]])

    def __call__(self, input_ids, attention_mask):
        return FakeOut(self.h)


@needs_stack
class ClsPoolingHand(unittest.TestCase):
    """Behaviour 2 on a hand fixture whose CLS and mean differ."""

    feed = {"input_ids": torch.zeros(1, 4, dtype=torch.long) if torch else None,
            "attention_mask": torch.tensor([[1, 1, 1, 0]]) if torch else None}

    def test_cre_is_cls_pooled_and_others_mean_pooled(self):
        self.assertEqual(TE.pooling_of("cre"), "cls")
        cls_v = TE.embed_fn(HandModel(), contextlib.nullcontext(), TE.pooling_of("cre"))(self.feed)
        self.assertTrue(torch.allclose(cls_v, torch.tensor([[1.0, 0.0]])))
        mean_v = TE.embed_fn(HandModel(), contextlib.nullcontext(), TE.pooling_of("jina"))(self.feed)
        want = torch.tensor([[1.0, 2.0]]) / 5 ** 0.5
        self.assertTrue(torch.allclose(mean_v, want, atol=1e-6))

    def test_export_cls_pool_ignores_the_mask_and_pool_refuses_an_unknown_name(self):
        X = L.export_module()
        h = HandModel().h.numpy()
        np.testing.assert_array_equal(X.cls_pool(h, np.array([[0, 0, 0, 0]])), [[1.0, 0.0]])
        np.testing.assert_allclose(X.pool(h, np.array([[1, 1, 1, 0]]), "mean"), [[1 / 3, 2 / 3]])
        np.testing.assert_array_equal(X.pool(h, np.array([[1, 1, 1, 0]]), "cls"), [[1.0, 0.0]])
        with self.assertRaises(KeyError):
            X.pool(h, np.array([[1, 1, 1, 0]]), "max")


class ClsPoolingPaths(CreWorld):
    """Behaviour 2: train_step, dev_eval, ort_dev_eval and C-P pool cre by CLS."""

    def spy_embed(self):
        seen = []
        real = TE.embed_fn

        def spy(model, autocast, pooling="mean"):
            seen.append(pooling)
            return real(model, autocast, pooling)
        p = mock.patch.object(TE, "embed_fn", spy)
        p.start()
        self.addCleanup(p.stop)
        return seen

    def step(self, model):
        a = self.parse(model)
        cpu = L.setup_torch(a)
        data = TE.Data(a)
        snap = L.S.path_of(TE.MODELS[model][1])
        toks = (L.tokenizer(snap, 32), L.tokenizer(snap, 32))
        m = TE.load_model(model, a, cpu)
        opt = torch.optim.AdamW(m.parameters(), lr=0.0)
        sched = torch.optim.lr_scheduler.LambdaLR(opt, lambda s: 1.0)
        out = TE.train_step(m, opt, sched, toks, data, list(range(6)), 1, cpu, a, L.autocast(a, cpu), step=0)
        ranks = TE.dev_eval(m, toks, data, cpu, a)
        return m, a, data, toks, out, ranks

    def test_train_step_and_dev_eval_pool_cre_by_cls_and_jina_by_mean(self):
        seen = self.spy_embed()
        with self.quiet():
            self.step("cre")
        self.assertEqual(seen, ["cls", "cls"])
        seen.clear()
        with self.quiet():
            self.step("jina")
        self.assertEqual(seen, ["mean", "mean"])

    def test_cre_dev_ranks_are_those_of_the_cls_vectors(self):
        with self.quiet():
            m, a, data, toks, _, ranks = self.step("cre")
        m.eval()  # dev_eval leaves the model in train mode

        def cls(tok, texts):
            out = []
            with torch.no_grad():
                for t in texts:
                    e = tok.encode(t)
                    h = m(input_ids=torch.tensor([e.ids]), attention_mask=torch.tensor([e.attention_mask])).last_hidden_state
                    out.append(torch.nn.functional.normalize(h[:, 0].double(), dim=-1)[0])
            return torch.stack(out).numpy()
        q = cls(toks[0], [x["text"] for x in data.dev_q])
        n = cls(toks[1], [t["structured"] for t in data.dev_nodes])
        self.assertEqual([r for *_, r in TE.dev_rank(q, n, data)], [r for *_, r in ranks])

    def test_ort_dev_eval_pools_cre_by_cls(self):
        a = self.parse("cre")
        data = TE.Data(a)
        snap = S.path_of("cre")
        d = self.out("fp32")
        self.X.export_dir(self.tiny(), "cre", d, snap)
        hows = []
        real = self.X.pool

        def spy(h, mask, how="mean"):
            hows.append(how)
            return real(h, mask, how)
        toks = (L.tokenizer(snap, 32), L.tokenizer(snap, 32))
        with mock.patch.object(self.X, "pool", spy):
            TE.ort_dev_eval(d / "model.onnx", toks, data, a)
        self.assertTrue(hows)
        self.assertEqual(set(hows), {"cls"})

    def test_cre_c_p_is_cls_pooled_and_recorded(self):
        model = self.tiny()
        d = self.out("fp32")
        self.X.export_dir(model, "cre", d, S.path_of("cre"))
        res = self.X.parity_embed(model, "cre", d / "model.onnx", self.X.tokenizer(S.path_of("cre"), 1024), ["f1 src"])
        self.assertEqual(res["pooling"], "cls")
        self.assertTrue(res["pass"])


class QueryPrefix(CreWorld):
    """Behaviour 3: cre queries (train, dev, absent rows) carry the prefix once; docs and
    jina/gte texts never do."""

    def data(self, model, *extra):
        return TE.Data(self.parse(model, *extra))

    def check_once(self, rows, raw):
        p = self.E.QUERY_PREFIX
        by_id = {r["id"]: r["text"] for r in raw}
        for r in rows:
            self.assertEqual(r["text"], p + by_id[r["id"]])
            self.assertFalse(r["text"][len(p):].startswith(p))

    def test_cre_train_and_dev_queries_are_prefixed_once_and_docs_never(self):
        p = self.E.QUERY_PREFIX
        self.assertEqual(TE.query_prefix("cre"), p)
        for extra in ((), ("--control", "shuffled")):
            with self.subTest(extra=extra):
                cre, jina = self.data("cre", *extra), self.data("jina", *extra)
                self.check_once(cre.train_q, jina.train_q)
                self.check_once(cre.dev_q, jina.dev_q)
                self.assertEqual(cre.texts, jina.texts)
                self.assertEqual(cre.dev_nodes, jina.dev_nodes)
                self.assertFalse(any(t.startswith(p) for t in cre.texts.values()))

    def test_jina_and_gte_queries_are_the_raw_gm456_texts(self):
        p = self.E.QUERY_PREFIX
        vdir = L.gm456_version_dir()
        raw = {q["id"]: q["text"] for split in ("train", "dev") for q in TE.D.load_queries(vdir, split)}
        for model in ("jina", "gte-small"):
            d = self.data(model)
            for q in d.train_q + d.dev_q:
                self.assertEqual(q["text"], raw[q["id"]])
                self.assertFalse(q["text"].startswith(p))

    def test_absent_rows_are_prefixed_for_cre_only(self):
        import test_gm738_train as T8
        base = self.data("jina")
        root = T8.write_absent(self.out("absent"), sorted(base.texts), base.dev_nodes[0]["repo"],
                               base.train_q[0]["language"])
        extra = ("--absent-dir", str(root), "--absent-weight", "0.5")
        cre, jina = self.data("cre", *extra), self.data("jina", *extra)
        rows = {json.loads(x)["id"]: json.loads(x)["text"] for f in ("train.jsonl", "dev.jsonl")
                for x in (root / f).read_text().splitlines()}
        self.assertTrue(jina.absent_train and jina.absent_dev)
        for r in jina.absent_train + jina.absent_dev:
            self.assertEqual(r["text"], rows[r["id"]])
        self.assertEqual(len(cre.absent_train), len(jina.absent_train))
        self.check_once(cre.absent_train, jina.absent_train)
        self.check_once(cre.absent_dev, jina.absent_dev)


class NomicLayers(CreWorld):
    """Behaviour 4: encoder_layers of NomicBert, --grad-checkpoint bit-equal on CPU."""

    def test_encoder_layers_are_nomicberts_two_blocks_and_berts_encoder_layer(self):
        m = self.tiny()
        layers = TE.encoder_layers(m)
        self.assertEqual(len(layers), 2)
        self.assertTrue(all(a is b for a, b in zip(layers, m.encoder.layers)))
        bert = self.X.load_torch("gte", S.path_of("gte-small"))
        self.assertTrue(all(a is b for a, b in zip(TE.encoder_layers(bert), bert.encoder.layer)))

    def loss_and_grads(self, ckpt):
        m = self.tiny()
        TE.grad_checkpoint(m, on=ckpt)
        m.train()
        ids = torch.randint(4, 30, (3, 9), generator=torch.Generator().manual_seed(5))
        mask = torch.ones_like(ids)
        mask[1, 6:] = 0
        torch.manual_seed(11)  # the dropout masks
        loss = m(input_ids=ids, attention_mask=mask).last_hidden_state[:, 0].pow(2).mean()
        loss.backward()
        return m, loss.item(), {n: p.grad.clone() for n, p in m.named_parameters() if p.grad is not None}

    def test_grad_checkpoint_gives_bit_equal_loss_and_gradients_and_off_leaves_no_forward(self):
        _, l0, g0 = self.loss_and_grads(False)
        m, l1, g1 = self.loss_and_grads(True)
        self.assertEqual(l0, l1)
        self.assertGreater(len(g0), 0)
        self.assertEqual(set(g0), set(g1))
        for n in g0:
            self.assertTrue(torch.equal(g0[n], g1[n]), n)
        self.assertTrue(any("forward" in layer.__dict__ for layer in TE.encoder_layers(m)))
        TE.grad_checkpoint(m, on=False)
        self.assertTrue(all("forward" not in layer.__dict__ for layer in TE.encoder_layers(m)))

    def test_bf16_with_grad_checkpoint_gives_a_finite_loss_and_gradients(self):
        a = self.parse("cre", "--bf16", "--grad-checkpoint")
        cpu = L.setup_torch(a)
        data = TE.Data(a)
        snap = S.path_of("cre")
        toks = (L.tokenizer(snap, 32), L.tokenizer(snap, 32))
        m = TE.load_model("cre", a, cpu)
        TE.grad_checkpoint(m, on=True)
        m.train()
        opt = torch.optim.AdamW(m.parameters(), lr=0.0)
        sched = torch.optim.lr_scheduler.LambdaLR(opt, lambda s: 1.0)
        with self.quiet():
            out = TE.train_step(m, opt, sched, toks, data, list(range(6)), 1, cpu, a, L.autocast(a, cpu), step=0)
        loss = out["loss"] if isinstance(out, dict) else out
        self.assertTrue(np.isfinite(float(loss)), out)
        grads = [p.grad for p in m.parameters() if p.grad is not None]
        self.assertTrue(grads)
        self.assertTrue(all(torch.isfinite(g.float()).all() for g in grads))


class CreExport(CreWorld):
    """Behaviour 5: the cre export (gm703's export_onnx, rotary pre-built, CPU) and C-P."""

    def export(self, model=None):
        model = model if model is not None else self.tiny()
        d = self.out("fp32")
        files = self.X.export_dir(model, "cre", d, S.path_of("cre"))
        return model, d, files

    def test_export_is_gm703s_graph_with_rotary_prebuilt_and_tokenizer_copied(self):
        calls = []
        real_pre = self.E.prebuild_rotary

        def spy(model, positions=self.E.ROTARY_POSITIONS):
            calls.append(positions)
            return real_pre(model, positions)
        with mock.patch.object(self.E, "prebuild_rotary", spy):
            model, d, files = self.export()
        self.assertEqual(calls, [2048])
        g = onnx.load(str(d / "model.onnx")).graph
        self.assertEqual([i.name for i in g.input], ["input_ids", "attention_mask"])
        self.assertEqual([o.name for o in g.output], ["last_hidden_state"])
        snap = S.path_of("cre")
        for f in ("tokenizer.json", "config.json"):
            self.assertEqual(files[f], sha256_file(snap / f))
            self.assertEqual(sha256_file(d / f), sha256_file(snap / f))
        self.assertEqual(files["model.onnx"], sha256_file(d / "model.onnx"))
        self.assertEqual(next(model.parameters()).device.type, "cpu")

    def test_c_p_passes_at_lengths_1_7_and_beyond_the_dummy_and_the_training_length(self):
        model, d, _ = self.export()
        tok = self.X.tokenizer(S.path_of("cre"), self.X.PARITY_TOKENS["cre"])
        words = "f1 src f2 body find variant".split()
        texts = {n: " ".join(itertools.islice(itertools.cycle(words), n)) for n in (1, 7, 17, 40, 300)}
        for n, t in texts.items():
            with self.subTest(tokens=n):
                self.assertEqual(len(tok.encode(t).ids), n + 2)  # [CLS] ... [SEP]
                res = self.X.parity_embed(model, "cre", d / "model.onnx", tok, [t])
                self.assertTrue(res["pass"], res)
        res = self.X.parity_embed(model, "cre", d / "model.onnx", tok, list(texts.values()))
        self.assertTrue(res["pass"], res)

    def test_a_planted_row_fails_c_p(self):
        model, d, _ = self.export()
        tok = self.X.tokenizer(S.path_of("cre"), self.X.PARITY_TOKENS["cre"])
        texts = ["f1", "f1 src f2 body", " ".join(["f3 src"] * 30)]
        self.X.plant_row(d / "model.onnx", d / "planted.onnx", PLANT)
        self.assertTrue(self.X.parity_embed(model, "cre", d / "model.onnx", tok, texts)["pass"])
        res = self.X.parity_embed(model, "cre", d / "planted.onnx", tok, texts)
        self.assertFalse(res["pass"], res)

    def test_recipe_control_rejects_cre(self):
        with self.assertRaises(SystemExit) as cm, self.quiet():
            self.X.main(["recipe-control", "--model", "cre"])
        self.assertEqual(cm.exception.code, 2)


class LoadTorch(CreWorld):
    """Behaviour 9: the custom-code check runs before transformers imports the code."""

    def test_a_changed_modeling_file_raises_code_mismatch_before_loading(self):
        bad = self.out("bad-snap")
        shutil.copytree(S.path_of("cre"), bad)
        with open(bad / "modeling_hf_nomic_bert.py", "a") as f:
            f.write("\n# changed\n")
        with mock.patch.object(transformers.AutoModel, "from_pretrained",
                               side_effect=AssertionError("remote code loaded")) as fp:
            with self.assertRaises(self.E.CodeMismatch):
                self.X.load_torch("cre", bad)
        fp.assert_not_called()

    def test_cre_loads_fp32_in_eval_mode_without_a_pooler(self):
        m = self.tiny()
        self.assertEqual(type(m).__name__, "NomicBertModel")
        self.assertFalse(m.training)
        self.assertIsNone(getattr(m, "pooler", None))
        self.assertFalse(any("pooler" in n for n, _ in m.named_parameters()))
        self.assertTrue(all(p.dtype == torch.float32 for p in m.parameters()))


class Args(CreWorld):
    """The trainer slice's 12 and the S2 probe of a cre final (export minutes)."""

    def test_lora_is_refused_for_cre_and_cre_config_differs_from_jinas(self):
        with self.assertRaises(SystemExit), self.quiet():
            self.parse("cre", "--mode", "lora")
        cre, jina = L.config_of(self.parse("cre", out="x")), L.config_of(self.parse("jina", out="x"))
        self.assertNotEqual(cre[1], jina[1])
        self.assertEqual(cre[0]["model"], "cre")

    def test_cre_grid_config_sha256_equals_the_one_before_the_qat_stage(self):
        self.assertEqual(L.config_of(TE.parse(grid_argv("cre")))[1], RELEASE_CONFIG_SHA["cre"])

    def test_export_minutes_is_kept_for_cre_final_but_not_part_of_its_config(self):
        a = self.parse("cre", "--export-minutes", "36", stage="final", out="x")
        b = self.parse("cre", "--export-minutes", "5", stage="final", out="x")
        self.assertEqual(a.export_minutes, 36.0)
        self.assertEqual(L.config_of(a), L.config_of(b))
        self.assertNotIn("export_minutes", L.config_of(a)[0])
        for model, stage in (("jina", "final"), ("cre", "grid")):
            self.assertFalse(hasattr(self.parse(model, "--export-minutes", "36", stage=stage, out="x"), "export_minutes"))

    def probe_exit(self, model, *extra):
        """Exit status of a final step stopped at step 5 (75) unless the S2 probe (ticks 1-4)
        stopped it first (76)."""
        argv = (["--model", model, "--stage", "final", "--out", str(self.out("probe"))] + HYPER + ENC
                + ["--epochs", "3", "--stop-after-steps", "5"] + list(extra))
        with self.assertRaises(SystemExit) as cm, self.quiet():
            TE.main(argv)
        return cm.exception.code

    def test_cre_final_probe_adds_export_minutes_per_job_step(self):
        self.assertEqual(self.probe_exit("cre", "--eta-limit-minutes", "30", "--export-minutes", "36"), ETA_EXIT)
        self.assertEqual(self.probe_exit("cre", "--eta-limit-minutes", "30", "--export-minutes", "10",
                                         "--job-steps", "2"), STOP)
        self.assertEqual(self.probe_exit("cre", "--eta-limit-minutes", "30", "--export-minutes", "10",
                                         "--job-steps", "4"), ETA_EXIT)

    def test_jina_final_probe_does_not_count_export_minutes(self):
        self.assertEqual(self.probe_exit("jina", "--eta-limit-minutes", "30", "--export-minutes", "36"), STOP)


def rank_evals(data, rank):
    return [(q["id"], q["target"], rank) for q in data.dev_q]


class CreFinalRun(CreWorld):
    """Behaviours 6 and N7/N8: one cre final run (ort_dev_eval mocked: base int8 rank 1, the
    candidate's int8 rank 10, so C-P2 misses) and its outputs."""

    @classmethod
    def setUpClass(cls):
        super().setUpClass()
        cls.run_out = cls.root / "runs" / "final" / "final"
        p = mock.patch.dict(os.environ, cls.world.env())
        v = mock.patch.object(GF.W, "VARIANT", GF.FX.VARIANT)
        with p, v:
            argv = ["--model", "cre", "--stage", "final", "--out", str(cls.run_out)] + HYPER + ENC
            a = TE.parse(argv)
            cls.ort_calls = []

            def ort(onnx_path, toks, data, a_):
                cls.ort_calls.append(Path(onnx_path))
                return rank_evals(data, 1.0 if len(cls.ort_calls) == 1 else 10.0)
            with mock.patch.object(TE, "ort_dev_eval", ort), contextlib.redirect_stdout(io.StringIO()), \
                    contextlib.redirect_stderr(io.StringIO()):
                cls.code = TE.run(a, argv)
        cls.export = json.loads((cls.run_out / "export.json").read_text())
        cls.train = json.loads((cls.run_out / "train.json").read_text())

    def test_q0_int8_is_r1_at_alpha_0_7_s7_with_the_calibration_sample_sha256(self):
        rec = self.export["int8"]["recipe"]
        self.assertEqual(rec["alpha"], 0.7)
        self.assertEqual(rec["weights"], "s7")
        self.assertIsNotNone(rec["smoothing_sha256"])
        self.assertGreater(rec["mul_nodes"], 0)
        self.assertEqual(rec["excluded"], [])
        self.assertEqual(rec["calib_sample_sha256"], sha256_file(CALIB))
        self.assertEqual(rec["fp32_model_onnx_sha256"], sha256_file(self.run_out / "onnx-fp32" / "model.onnx"))
        q = self.run_out / self.export["int8"]["dir"]
        self.assertEqual(self.export["int8"]["files"]["model.onnx"], sha256_file(q / "model.onnx"))
        ex = json.loads((q / "EXPORT.json").read_text())
        self.assertEqual((ex["alpha"], ex["weights"], ex["recipe"]), (0.7, "s7", "smooth+dynamic"))

    def test_q0_c_p2_floor_uses_the_bases_own_r1_gap_and_is_a_signal_only(self):
        c = self.export["cp2"]
        self.assertEqual(len(self.ort_calls), 2)
        self.assertEqual(self.ort_calls[1], self.run_out / "onnx-int8" / "model.onnx")
        self.assertEqual(c["baseInt8DevMrr"], 1.0)
        self.assertEqual(c["int8DevMrr"], 0.1)
        self.assertAlmostEqual(c["baseGap"], c["baseFp32DevMrr"] - 1.0)
        self.assertAlmostEqual(c["floor"], c["fp32DevMrr"] - (c["baseFp32DevMrr"] - 1.0 + 0.01))
        self.assertEqual(c["baseFp32DevMrr"], self.read(self.run_out, "result.json")["base"]["mrr"])
        self.assertFalse(c["pass"])
        self.assertIs(c["signalOnly"], True)
        self.assertTrue(self.export["cp"]["pass"])
        self.assertEqual(self.code, 0)

    def test_saved_weights_hash_to_best_params_and_reload_to_the_same_cls_vectors(self):
        w = self.export["weights"]
        f = self.run_out / w["file"]
        self.assertEqual(w["file"], "weights/model.safetensors")
        self.assertEqual(w["sha256"], sha256_file(f))
        self.assertEqual(w["paramsSha256"], self.train["bestParamsSha256"])
        from safetensors.torch import load_file
        sd = load_file(str(f))
        self.assertEqual(L.params_sha256(sd), self.train["bestParamsSha256"])
        m = self.tiny()
        L.load_trainable(m, sd)
        sess = self.X.ort_session(self.run_out / "onnx-fp32" / "model.onnx")
        ids = np.array([[2, 5, 6, 7, 3]])
        mask = np.ones_like(ids)
        with torch.no_grad():
            t = m(input_ids=torch.tensor(ids), attention_mask=torch.tensor(mask)).last_hidden_state[:, 0].numpy()
        o = sess.run(None, {"input_ids": ids, "attention_mask": mask})[0][:, 0]
        np.testing.assert_allclose(t, o, atol=1e-5)
        base = self.tiny()
        with torch.no_grad():
            b = base(input_ids=torch.tensor(ids), attention_mask=torch.tensor(mask)).last_hidden_state[:, 0].numpy()
        self.assertFalse(np.allclose(b, t, atol=1e-5), "the run trained the weights")

    def test_fp32_export_json_has_gm703s_keys_and_the_finetune_shas(self):
        d = self.run_out / "onnx-fp32"
        ex = json.loads((d / "EXPORT.json").read_text())
        snap = S.path_of("cre")
        self.assertEqual((ex["repo"], ex["revision"]), (self.E.REPO, self.E.REVISION))
        self.assertEqual(ex["code_sha256"], self.E.CODE_SHA256)
        self.assertEqual(ex["tokenizer_sha256"], sha256_file(d / "tokenizer.json"))
        self.assertEqual((ex["opset"], ex["rotary_positions"]), (17, 2048))
        self.assertEqual((ex["inputs"], ex["output"]), (["input_ids", "attention_mask"], "last_hidden_state"))
        self.assertEqual((ex["pooling"], ex["query_prefix"], ex["precision"]), ("cls", self.E.QUERY_PREFIX, "fp32"))
        self.assertEqual(ex["model_onnx_sha256"], sha256_file(d / "model.onnx"))
        self.assertEqual(ex["model_onnx_bytes"], (d / "model.onnx").stat().st_size)
        self.assertEqual(ex["model_safetensors_sha256"], sha256_file(self.run_out / "weights" / "model.safetensors"))
        self.assertEqual(ex["base_model_safetensors_sha256"], sha256_file(snap / "model.safetensors"))
        self.assertEqual(ex["finetune"]["paramsSha256"], self.train["bestParamsSha256"])
        self.assertEqual(self.export["fp32"]["files"]["EXPORT.json"], sha256_file(d / "EXPORT.json"))

    def test_gm736_recipe_accepts_the_fp32_dir_and_its_int8_merges_the_keys(self):
        R = TE.recipe_module()
        work = self.out("m9")
        with self.quiet():
            rc = R.main(["--sweep", "0.7", "--weights", "s7", "--limit", "4", "--fp32-dir", str(self.run_out / "onnx-fp32"),
                         "--models", str(work / "models"), "--work", str(work / "work")])
        self.assertEqual(rc, 0)
        ex = json.loads((self.run_out / "onnx-int8" / "EXPORT.json").read_text())
        self.assertEqual(ex["finetune"]["paramsSha256"], self.train["bestParamsSha256"])
        self.assertEqual(ex["precision"], "int8")


class CP2Gating(CreWorld):
    """N7: cre's C-P2 is a signal; a failing C-P still fails the step; jina's C-P2 still gates."""

    def export_final(self, model_name, int8_rank, plant=False):
        a = self.parse(model_name, stage="final")
        data = TE.Data(a)
        snap = L.S.path_of(TE.MODELS[model_name][1])
        toks = (L.tokenizer(snap, 32), L.tokenizer(snap, 32))
        model = TE.load_model(model_name, a, torch.device("cpu"))
        out = Path(a.out)
        out.mkdir(parents=True)
        calls = iter([rank_evals(data, 1.0), rank_evals(data, int8_rank)])
        ctx = contextlib.ExitStack()
        ctx.enter_context(mock.patch.object(TE, "ort_dev_eval", lambda *x: next(calls)))
        ctx.enter_context(self.quiet())
        if plant:
            real = self.X.export_dir

            def planted(torch_model, model, out_dir, snap_dir=None):
                files = real(torch_model, model, out_dir, snap_dir)
                if Path(out_dir).name == "onnx-fp32":
                    self.X.plant_row(Path(out_dir) / "model.onnx", Path(out_dir) / "model.onnx", 100.0)
                return files
            ctx.enter_context(mock.patch.object(self.X, "export_dir", planted))
        with ctx:
            return TE.export_final(model, 0.5, 0.5, toks, data, a, out)

    def test_a_failing_cre_c_p2_still_returns_ok(self):
        res, ok = self.export_final("cre", 10.0)
        self.assertFalse(res["cp2"]["pass"])
        self.assertIs(res["cp2"]["signalOnly"], True)
        self.assertTrue(res["cp"]["pass"])
        self.assertTrue(ok)

    def test_a_failing_cre_c_p_returns_not_ok(self):
        res, ok = self.export_final("cre", 1.0, plant=True)
        self.assertFalse(res["cp"]["pass"])
        self.assertFalse(ok)

    def test_jina_c_p2_still_gates_without_a_signal_only_key(self):
        res, ok = self.export_final("jina", 10.0)
        self.assertFalse(res["cp2"]["pass"])
        self.assertNotIn("signalOnly", res["cp2"])
        self.assertFalse(ok)


if __name__ == "__main__":
    unittest.main()
