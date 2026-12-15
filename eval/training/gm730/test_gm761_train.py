"""Tests of the GM-761 trainer changes (docs/design/GM-761-round2.md sections 4, 7 and 12,
behaviours 4-7 and the training half of the slice's list): trainlib.select_epoch "name", the
config sha256 of runs without --names-dir, Data.load_names, dev name metrics, --select name,
the parse rules, LoRA on CodeRankEmbed (adapters, merged export, route cre2).

The tiny world is test_gm737_cre's: gm730_fixture.World plus a 2-layer random NomicBert under
the pinned cre name (the pinned code files come from the real snapshot; skipped without it).
No download; CPU only.

Run: python -m pytest eval/training/gm730/test_gm761_train.py
"""

import contextlib
import hashlib
import io
import json
import os
import sys
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest import mock

import numpy as np

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import test_gm737_cre as T7  # noqa: E402
import gm730_fixture as GF  # noqa: E402

torch, TE, L, S = T7.torch, getattr(T7, "TE", None), getattr(T7, "L", None), T7.S
CRE_TARGETS = ",".join(("Wqkv", "out_proj", "fc11", "fc12", "fc2"))
needs_stack = T7.needs_stack
needs_cre = T7.needs_cre
# one grid config of route cre2 as make_jobs writes it, minus the lr the tiny run overrides
FULL = ["--mode", "full", "--lr", "1e-5", "--tau", "0.05", "--alpha", "0"]
LORA = ["--mode", "lora", "--rank", "16", "--lora-targets", CRE_TARGETS, "--lr", "2e-4", "--tau", "0.05", "--alpha", "0"]
ENC_NO_LR = [x for i, x in enumerate(T7.ENC) if not (x == "--lr" or (i and T7.ENC[i - 1] == "--lr"))]


def hist(*rows):
    """[{epoch, mrr, nameMrr}] from (mrr, nameMrr) pairs, epoch 0 first."""
    return [{"epoch": i, "mrr": m, "nameMrr": n} for i, (m, n) in enumerate(rows)]


# ---- select_epoch "name" (behaviour 4) ------------------------------------------------------------
@needs_stack
class SelectEpochName(unittest.TestCase):
    def sel(self, h, band=0.010, ref=0.56):
        return L.select_epoch(h, "name", band, ref)

    def test_the_highest_name_mrr_among_epochs_in_the_band_wins(self):
        h = hist((0.50, 0.9), (0.56, 0.30), (0.56, 0.35), (0.57, 0.20))
        self.assertEqual(self.sel(h), 2)

    def test_band_eligibility_is_ref_minus_band_inclusive(self):
        h = hist((0.60, 0.9), (0.5500, 0.9), (0.5499, 0.99))
        self.assertEqual(self.sel(h), 1)  # ref - band = 0.55: epoch 1 is in, epoch 2 is out
        self.assertEqual(self.sel(h, band=0.0001), None)
        self.assertEqual(self.sel(h, band=0.011, ref=0.56), 2)

    def test_ties_go_to_the_higher_mrr_then_the_earlier_epoch(self):
        self.assertEqual(self.sel(hist((0.5, 0.0), (0.56, 0.4), (0.57, 0.4), (0.57, 0.4))), 2)
        self.assertEqual(self.sel(hist((0.5, 0.0), (0.57, 0.4), (0.57, 0.4))), 1)

    def test_none_when_no_epoch_is_eligible_and_epoch_0_is_never_selected(self):
        self.assertIsNone(self.sel(hist((0.9, 0.9), (0.40, 0.9), (0.41, 0.9))))
        self.assertIsNone(self.sel(hist((0.9, 0.9))))
        self.assertEqual(self.sel(hist((0.9, 0.99), (0.56, 0.1), (0.56, 0.2))), 2)

    def test_epochs_without_a_name_mrr_are_skipped(self):
        h = [{"epoch": 0, "mrr": 0.5}, {"epoch": 1, "mrr": 0.56}, {"epoch": 2, "mrr": 0.56, "nameMrr": 0.1}]
        self.assertEqual(self.sel(h), 2)
        self.assertIsNone(self.sel([{"epoch": 1, "mrr": 0.56}]))

    def test_without_a_ref_the_band_reference_is_the_best_mrr_of_epochs_from_1(self):
        h = hist((0.99, 0.5), (0.50, 0.9), (0.60, 0.1))
        self.assertEqual(L.select_epoch(h, "name", 0.010, None), 2)

    def test_an_unknown_rule_raises(self):
        with self.assertRaises(ValueError):
            L.select_epoch(hist((0.5, 0.5), (0.5, 0.5)), "nonsense", 0.01, 0.5)

    def test_mrr_and_absent_rules_are_unchanged(self):
        h = [{"epoch": 0, "mrr": 0.5}, {"epoch": 1, "mrr": 0.6, "cwAbsent": 0.3}, {"epoch": 2, "mrr": 0.6, "cwAbsent": 0.1}]
        self.assertEqual(L.select_epoch(h), 1)
        self.assertEqual(L.select_epoch(h, "absent", 0.01, 0.6), 2)


@needs_stack
class SelectEpochFixed(unittest.TestCase):
    def test_the_fixed_epoch_is_returned_whatever_the_dev_scores_are(self):
        h = hist((0.5, 0.5), (0.40, 0.1), (0.70, 0.9))
        self.assertEqual(L.select_epoch(h, "fixed", epoch=1), 1)
        self.assertEqual(L.select_epoch(h, "fixed", 0.010, 0.9, epoch=2), 2)
        self.assertEqual(L.select_epoch(h[:2], "fixed", epoch=1), 1)

    def test_none_until_the_history_reaches_the_epoch(self):
        h = hist((0.5, 0.5), (0.6, 0.5))
        self.assertIsNone(L.select_epoch(h, "fixed", epoch=2))
        self.assertIsNone(L.select_epoch(h[:1], "fixed", epoch=1))

    def test_other_rules_ignore_the_epoch_argument(self):
        h = hist((0.5, 0.5), (0.6, 0.9), (0.58, 0.1))
        self.assertEqual(L.select_epoch(h, epoch=2), 1)
        self.assertEqual(L.select_epoch(h, "name", 0.05, 0.6, epoch=2), 1)
        self.assertEqual(L.select_epoch(h, "mrr"), 1)


# ---- parse (behaviour 6, spec 12.6) --------------------------------------------------------------
@needs_stack
class ParseRules(unittest.TestCase):
    BASE = ["--model", "cre", "--stage", "grid", "--out", "x", "--lr", "1e-5", "--tau", "0.05", "--alpha", "0"]

    def parse(self, *extra, base=None):
        return TE.parse((base or self.BASE) + list(extra))

    def refuses(self, *extra, base=None, fragment=None):
        err = io.StringIO()
        with self.assertRaises(SystemExit) as cm, contextlib.redirect_stderr(err):
            self.parse(*extra, base=base)
        self.assertEqual(cm.exception.code, 2)
        if fragment:
            self.assertIn(fragment, err.getvalue())

    def test_lora_on_cre_needs_explicit_targets(self):
        self.refuses("--mode", "lora", fragment="--lora-targets")

    def test_lora_on_cre_refuses_a_target_that_is_not_nomicberts(self):
        self.refuses("--mode", "lora", "--lora-targets", "query,key", fragment="query")
        self.refuses("--mode", "lora", "--lora-targets", "Wqkv,dense", fragment="dense")
        self.refuses("--mode", "lora", "--lora-targets", "", fragment="none")

    def test_lora_on_cre_with_the_five_names_passes_and_keeps_them_in_order(self):
        a = self.parse("--mode", "lora", "--lora-targets", CRE_TARGETS)
        self.assertEqual(TE.lora_targets(a), list(TE.CRE_LORA_TARGETS))
        self.assertEqual(len(TE.CRE_LORA_TARGETS), 5)
        self.assertEqual(TE.lora_targets(self.parse("--mode", "lora", "--lora-targets", "Wqkv,fc2")), ["Wqkv", "fc2"])

    def test_lora_on_gte_small_is_refused_and_on_jina_keeps_its_six_default_names(self):
        gte = ["--model", "gte-small", "--stage", "grid", "--out", "x", "--lr", "1e-5"]
        self.refuses("--mode", "lora", base=gte, fragment="jina")
        jina = ["--model", "jina", "--stage", "grid", "--out", "x", "--lr", "1e-5"]
        self.assertEqual(TE.lora_targets(self.parse("--mode", "lora", base=jina)),
                         TE.JINA_LORA_TARGETS.split(","))

    def test_select_name_needs_names_dir_and_a_mrr_ref(self):
        self.refuses("--select", "name", "--mrr-ref", "0.5", fragment="--select name")
        self.refuses("--select", "name", "--names-dir", "d", fragment="--select name")
        a = self.parse("--select", "name", "--names-dir", "d", "--mrr-ref", "0.5")
        self.assertEqual((a.select, a.names_dir, a.mrr_ref), ("name", "d", 0.5))

    def test_select_fixed_needs_an_epoch_within_one_to_epochs(self):
        for extra in (("--epochs", "3"), ("--epoch", "0", "--epochs", "3"), ("--epoch", "4", "--epochs", "3")):
            with self.subTest(extra=extra):
                self.refuses("--select", "fixed", *extra, fragment="--select fixed needs --epoch")
        a = self.parse("--select", "fixed", "--epoch", "3", "--epochs", "3")
        self.assertEqual((a.select, a.epoch), ("fixed", 3))
        self.assertEqual(self.parse("--select", "fixed", "--epoch", "1", "--epochs", "3").epoch, 1)

    def test_epoch_is_unused_by_the_other_rules(self):
        self.assertIsNone(self.parse().epoch)
        self.assertEqual(self.parse("--epoch", "9").select, "mrr")
        a = self.parse("--select", "name", "--names-dir", "d", "--mrr-ref", "0.5", "--epoch", "9")
        self.assertEqual(a.select, "name")

    def test_names_dir_and_absent_dir_are_not_combined(self):
        self.refuses("--names-dir", "d", "--absent-dir", "e", fragment="not combined")
        self.parse("--names-dir", "d")
        self.parse("--absent-dir", "e")

    def test_the_qat_stage_refuses_name_rows(self):
        qat = ["--model", "cre", "--stage", "qat", "--out", "x", "--lr", "1e-5", "--init-weights", "w",
               "--init-sha256", "s", "--steps", "3"]
        self.parse(base=qat)
        self.refuses("--names-dir", "d", base=qat, fragment="name rows")


@needs_stack
class ConfigSha(unittest.TestCase):
    """Behaviour 11: a run without --names-dir has the config (and sha256) it had before the flag."""

    def test_names_dir_off_is_left_out_of_the_config_and_on_changes_the_sha(self):
        base = ["--model", "cre", "--stage", "grid", "--out", "x", "--lr", "1e-5", "--tau", "0.05", "--alpha", "0"]
        off, on = L.config_of(TE.parse(base)), L.config_of(TE.parse(base + ["--names-dir", "d"]))
        self.assertNotIn("names_dir", off[0])
        self.assertEqual(on[0]["names_dir"], "d")
        self.assertNotEqual(off[1], on[1])
        self.assertIn("names_dir", L.OFF_DEFAULTS)

    def test_the_default_lora_targets_are_still_stored_as_jinas_six_for_every_model(self):
        for model in ("jina", "gte-small", "cre"):
            cfg = L.config_of(TE.parse(["--model", model, "--stage", "grid", "--out", "x", "--lr", "1e-5"]))[0]
            self.assertEqual(cfg["lora_targets"], TE.JINA_LORA_TARGETS, model)

    def test_cre_lora_with_explicit_targets_stores_them_and_a_cre_full_config_is_unchanged(self):
        full = L.config_of(TE.parse(["--model", "cre", "--stage", "grid", "--out", "x", "--lr", "1e-5"]))
        lora = L.config_of(TE.parse(["--model", "cre", "--stage", "grid", "--out", "x", "--lr", "1e-5", "--mode", "lora",
                                     "--lora-targets", CRE_TARGETS]))
        self.assertEqual(lora[0]["lora_targets"], CRE_TARGETS)
        self.assertEqual(full[0]["lora_targets"], TE.JINA_LORA_TARGETS)
        self.assertNotEqual(full[1], lora[1])


# ---- name rows in Data (behaviours 5, 12, 13 of the list) -----------------------------------------
def write_names(root, keys, dev_nodes, language, repo):
    """A names.py output under root. Train rows: six rows of the world's nodes, one whose
    target has no text (dropped), one with an unknown negative (removed from the row). Dev rows:
    three of the world's dev nodes and one of a repo without dev nodes."""
    root = Path(root)
    root.mkdir(parents=True)
    mk = lambda i, target, negs, rp=repo: {"id": f"{rp}-n{i:04d}", "split": "train", "repo": rp,  # noqa: E731
                                           "language": language, "target": target, "text": f"nm{i}tok",
                                           "positives": [target], "answersAlso": [],
                                           "negatives": [{"key": k} for k in negs], "shape": "name"}
    train = [mk(i, keys[i], keys[i + 1:i + 5]) for i in range(1, 7)]
    train[0]["negatives"].append({"key": "nowhere:neg"})
    train.append(mk(7, "nowhere:target", keys[:3]))
    dev = [dict(mk(i, dev_nodes[i]["key"], keys[i:i + 3], repo), split="dev", id=f"{repo}-d{i:04d}") for i in range(3)]
    dev.append(dict(mk(9, keys[0], [], "elsewhere"), split="dev", id="elsewhere-d0009"))
    files = {}
    for name, rows in (("train.jsonl", train), ("dev.jsonl", dev)):
        (root / name).write_text("".join(json.dumps(r) + "\n" for r in rows))
        files[name] = hashlib.sha256((root / name).read_bytes()).hexdigest()
    (root / "manifest.json").write_text(json.dumps({"version": "names-v1", "files": files}))
    return root


@needs_cre
class NamesBase(T7.CreWorld):
    """The tiny cre world plus a names.py output; no tests of its own."""

    @classmethod
    def setUpClass(cls):
        super().setUpClass()
        with mock.patch.dict(os.environ, cls.world.env()), mock.patch.object(GF.W, "VARIANT", GF.FX.VARIANT):
            d = TE.Data(TE.parse(["--model", "cre", "--stage", "grid", "--out", "x"] + T7.HYPER + T7.ENC))
        cls.keys, cls.dev_nodes = sorted(d.texts), d.dev_nodes
        cls.language, cls.repo = d.train_q[0]["language"], d.dev_nodes[0]["repo"]
        cls.names = write_names(cls.root / "names", cls.keys, cls.dev_nodes, cls.language, cls.repo)


@needs_cre
class NamesWorld(NamesBase):
    def data(self, model, *extra, names=True):
        extra = (["--names-dir", str(self.names)] if names else []) + list(extra)
        return TE.Data(self.parse(model, *extra))

    def test_a_manifest_sha256_mismatch_raises_naming_the_file(self):
        bad = self.out("bad-names")
        import shutil
        shutil.copytree(self.names, bad)
        (bad / "dev.jsonl").write_text((bad / "dev.jsonl").read_text() + "\n")
        with self.assertRaises(SystemExit) as cm:
            TE.Data(self.parse("cre", "--names-dir", str(bad)))
        self.assertIn("dev.jsonl", str(cm.exception.code))
        self.assertIn("sha256", str(cm.exception.code))

    def test_train_name_rows_are_prefixed_and_appended_after_the_unchanged_nl_rows(self):
        plain, d = self.data("cre", names=False), self.data("cre")
        n = len(plain.train_q)
        self.assertEqual(d.train_q[:n], plain.train_q)
        added = d.train_q[n:]
        self.assertEqual(len(added), d.names_info["train"])
        self.assertEqual(len(added), 6)  # seven rows, one without a gold text
        p = self.E.QUERY_PREFIX
        self.assertTrue(all(r["text"].startswith(p + "nm") and not r["text"][len(p):].startswith(p) for r in added))
        self.assertTrue(all(r["gold"] in d.texts for r in added))
        self.assertNotIn("nowhere:neg", [k for r in added for k in r["negatives"]])
        self.assertEqual(d.names_info["dropped"], {"noGoldText": 1, "negativesWithoutText": 1, "devRowsWithoutNodes": 1})
        self.assertEqual(d.names_info["manifestSha256"], L.S.sha256_file(self.names / "manifest.json"))

    def test_nl_dev_rows_are_unchanged_and_dev_name_rows_stay_out_of_train(self):
        plain, d = self.data("cre", names=False), self.data("cre")
        self.assertEqual(d.dev_q, plain.dev_q)
        self.assertEqual([q["id"] for q in d.dev_q], [q["id"] for q in plain.dev_q])
        self.assertEqual(len(d.names_dev), 3)
        self.assertEqual({r["repo"] for r in d.names_dev}, {self.repo})
        self.assertTrue(all(r["text"].startswith(self.E.QUERY_PREFIX) for r in d.names_dev))
        dev_ids = {r["id"] for r in d.names_dev}
        self.assertFalse(dev_ids & {q["id"] for q in d.train_q})
        self.assertFalse(dev_ids & {q["id"] for q in d.dev_q})
        self.assertEqual(plain.names_dev, [])
        self.assertIsNone(plain.names_info)

    def test_jina_name_rows_carry_no_prefix(self):
        d = self.data("jina")
        self.assertTrue(all(r["text"].startswith("nm") for r in d.train_q[-6:] + d.names_dev))

    def test_shuffled_control_deranges_name_rows_among_themselves_and_nl_rows_as_before(self):
        shuf_plain = self.data("cre", "--control", "shuffled", names=False)
        d = self.data("cre", "--control", "shuffled")
        n = len(shuf_plain.train_q)
        self.assertEqual(d.train_q[:n], shuf_plain.train_q)
        name_targets = {r["target"] for r in map(json.loads, (self.names / "train.jsonl").read_text().splitlines())}
        added = d.train_q[n:]
        self.assertTrue(added)
        for r in added:
            self.assertIn("labelsOf", r)
            self.assertEqual(r["gold"], r["labelsOf"])
            self.assertIn(r["gold"], name_targets)
            self.assertNotEqual(r["gold"], r["target"])

    def test_a_names_dir_with_no_usable_train_row_raises(self):
        root = self.out("empty-names")
        write_names(root, self.keys, self.dev_nodes, self.language, self.repo)
        rows = [json.loads(l) for l in (root / "train.jsonl").read_text().splitlines()]
        (root / "train.jsonl").write_text(json.dumps(dict(rows[0], target="nowhere:t", positives=["nowhere:t"])) + "\n")
        man = json.loads((root / "manifest.json").read_text())
        man["files"]["train.jsonl"] = hashlib.sha256((root / "train.jsonl").read_bytes()).hexdigest()
        (root / "manifest.json").write_text(json.dumps(man))
        with self.assertRaises(SystemExit) as cm:
            TE.Data(self.parse("cre", "--names-dir", str(root)))
        self.assertIn("no train name rows", str(cm.exception.code))


# ---- dev name metrics (behaviour 14) -------------------------------------------------------------
@needs_stack
class DevNames(unittest.TestCase):
    def test_name_rows_are_ranked_over_the_dev_nodes_of_their_own_repo(self):
        nodes = [{"repo": "r1", "key": k} for k in ("n1a", "n1b", "n1c")] + [{"repo": "r2", "key": k} for k in ("m1", "m2")]
        nmat = np.array([[1, 0], [0.6, 0.8], [0, 1], [1, 0], [0, 1]], float)
        rows = [{"id": "q1", "repo": "r1", "target": "n1b", "positives": ["n1b"], "answersAlso": []},
                {"id": "q2", "repo": "r2", "target": "m2", "positives": ["m2"], "answersAlso": []}]
        mmat = np.array([[1, 0], [0.6, 0.8]], float)
        data = SimpleNamespace(dev_nodes=nodes, names_dev=rows)
        got = TE.dev_names(mmat, nmat, data)
        # q1 ranks n1b second among r1's nodes (an r2 node equal to the query does not count);
        # q2 ranks m2 first
        self.assertEqual(got, {"nameMrr": 0.75, "nameTop1": 0.5, "nameN": 2})


@needs_cre
class DevNamesOnTheTinyModel(NamesBase):
    def setUp(self):
        super().setUp()
        self.a = self.parse("cre", "--names-dir", str(self.names))
        self.cpu = L.setup_torch(self.a)
        self.d = TE.Data(self.a)
        snap = L.S.path_of("cre")
        self.toks = (L.tokenizer(snap, 32), L.tokenizer(snap, 32))
        torch.manual_seed(0)
        self.m = TE.load_model("cre", self.a, self.cpu)

    def test_dev_eval_all_adds_name_metrics_only_when_asked_and_leaves_the_nl_ranks_alone(self):
        ev, cw, nm = TE.dev_eval_all(self.m, self.toks, self.d, self.cpu, self.a, names=True)
        ev2, cw2, nm2 = TE.dev_eval_all(self.m, self.toks, self.d, self.cpu, self.a, names=False)
        self.assertIsNone(cw)
        self.assertIsNone(nm2)
        self.assertEqual(set(nm), {"nameMrr", "nameTop1", "nameN"})
        self.assertEqual(nm["nameN"], len(self.d.names_dev))
        self.assertEqual(ev, ev2)
        plain = TE.Data(self.parse("cre"))
        ev3, _, _ = TE.dev_eval_all(self.m, self.toks, plain, self.cpu, self.parse("cre"), names=False)
        self.assertEqual(ev, ev3)  # NL ranks equal a run without name rows on the same weights

    def test_dev_eval_keeps_its_old_return_shape(self):
        ev = TE.dev_eval(self.m, self.toks, self.d, self.cpu, self.a)
        self.assertIsInstance(ev, list)
        self.assertEqual(len(ev), len(self.d.dev_q))
        self.assertEqual(len(ev[0]), 3)


# ---- LoRA on cre, selection and route (behaviours 7, 15, 17, 18 of the list) ----------------------
def run_quiet(argv, ort=None):
    a = TE.parse(argv)
    calls = []

    def fake_ort(onnx_path, toks, data, a_):
        calls.append(onnx_path)
        return [(q["id"], q["target"], 1.0 if len(calls) == 1 else 10.0) for q in data.dev_q]
    with mock.patch.object(TE, "ort_dev_eval", ort or fake_ort), contextlib.redirect_stdout(io.StringIO()), \
            contextlib.redirect_stderr(io.StringIO()):
        code = TE.run(a, argv)
    return code


@needs_cre
class SelectNameInRuns(NamesBase):
    def run_grid(self, name, hyper, *extra):
        out = self.out(name)
        argv = ["--model", "cre", "--stage", "grid", "--out", str(out)] + hyper + ENC_NO_LR + list(extra)
        self.assertEqual(run_quiet(argv), 0)
        return out, json.loads((out / "train.json").read_text()), json.loads((out / "result.json").read_text())

    def test_in_band_run_selects_the_highest_dev_name_mrr_from_epoch_1_and_records_it(self):
        out, tj, res = self.run_grid("sel-in", FULL, "--names-dir", str(self.names), "--select", "name", "--mrr-ref", "0.0")
        h = tj["history"]
        self.assertEqual([x["epoch"] for x in h], [0, 1, 2])
        self.assertTrue(all({"nameMrr", "nameTop1", "nameN"} <= set(x) for x in h))
        later = [x for x in h if x["epoch"] >= 1]
        want = sorted(later, key=lambda x: (-x["nameMrr"], -x["mrr"], x["epoch"]))[0]["epoch"]
        self.assertEqual(tj["selection"], {"rule": "name", "band": 0.01, "ref": 0.0, "inBand": True})
        self.assertEqual(res["best"]["epoch"], want)
        self.assertGreaterEqual(res["best"]["epoch"], 1)
        self.assertEqual([(x["epoch"], x["nameMrr"]) for x in tj["names"]["history"]], [(x["epoch"], x["nameMrr"]) for x in h])
        self.assertEqual(tj["names"]["train"], 6)

    def test_out_of_band_run_falls_back_to_the_best_mrr_epoch_and_says_so(self):
        out, tj, res = self.run_grid("sel-out", FULL, "--names-dir", str(self.names), "--select", "name", "--mrr-ref", "9.0")
        self.assertFalse(tj["selection"]["inBand"])
        self.assertIn("fallback", tj["selection"])
        best = max(tj["history"], key=lambda x: (x["mrr"], -x["epoch"]))["epoch"]
        self.assertEqual(res["best"]["epoch"], best)

    def test_route_is_cre2_with_names_and_cre_without_and_the_grid_args_are_recognised(self):
        import make_jobs as MJ
        out, tj, res = self.run_grid("route2", FULL, "--names-dir", str(self.names))
        self.assertEqual(res["route"], "cre2")
        self.assertEqual(res["args"], dict(MJ.grid("cre2"))["full-lr1e-5-names"])
        self.assertEqual(res["name"], out.name)
        out, tj0, res0 = self.run_grid("route1", FULL)
        self.assertEqual(res0["route"], "cre")
        self.assertNotIn("names", tj0)
        self.assertNotIn("selection", tj0)
        self.assertTrue(all("nameMrr" not in x for x in tj0["history"]))
        out, _, res_l = self.run_grid("route2-lora", LORA, "--names-dir", str(self.names))
        self.assertEqual((res_l["route"], res_l["args"]), ("cre2", dict(MJ.grid("cre2"))["lora-r16-lr2e-4-names"]))


@needs_cre
class SelectFixedInRuns(NamesBase):
    """Tiny full-FT finals with --select fixed: the kept epoch's weights are the saved ones whatever the dev MRR
    of the epochs does. Both epochs 1 and 2 are run, so at least one differs from the best-MRR epoch."""

    def run_final(self, epoch):
        out = self.out(f"fixed-{epoch}")
        seen = {}
        real_eval = TE.dev_eval_all

        def eval_all(model, toks, data, device, a, absent=False, names=False):
            r = real_eval(model, toks, data, device, a, absent=absent, names=names)
            seen[len(seen)] = L.params_sha256(L.trainable_state(model))
            return r
        with mock.patch.object(TE, "dev_eval_all", eval_all):
            argv = ["--model", "cre", "--stage", "final", "--out", str(out / "out" / "final")] + FULL + ENC_NO_LR + \
                ["--names-dir", str(self.names), "--select", "fixed", "--epoch", str(epoch)]
            self.assertEqual(run_quiet(argv), 0)
        fin = out / "out" / "final"
        return seen, json.loads((fin / "train.json").read_text()), json.loads((fin / "result.json").read_text())

    def test_the_fixed_epochs_params_are_kept_and_recorded_for_epoch_1_and_2(self):
        for epoch in (1, 2):
            with self.subTest(epoch=epoch):
                seen, tj, res = self.run_final(epoch)
                self.assertEqual(tj["selection"], {"rule": "fixed", "band": 0.01, "ref": None, "inBand": True})
                self.assertEqual(res["best"]["epoch"], epoch)
                self.assertEqual(tj["bestParamsSha256"], seen[epoch])
                if epoch == 1:
                    self.assertNotEqual(seen[1], seen[2])
                    self.assertEqual(tj["lastParamsSha256"], seen[2])


@needs_cre
class LoraOnCre(NamesBase):
    """One tiny LoRA final with name selection: ep 0 name MRR 0.5, ep 1 0.9, ep 2 0.1 (injected), so
    epoch 1 is selected online and its adapters are the exported ones."""

    @classmethod
    def setUpClass(cls):
        super().setUpClass()
        cls.run_out = cls.root / "runs" / "lora" / "out" / "final"
        cls.at_epoch, cls.wrapped = {}, {}
        real_eval, real_export = TE.dev_eval_all, TE.export_final
        injected = iter([0.5, 0.9, 0.1])

        def eval_all(model, toks, data, device, a, absent=False, names=False):
            ev, cw, nm = real_eval(model, toks, data, device, a, absent=absent, names=names)
            if nm is not None:
                nm = dict(nm, nameMrr=next(injected))
                cls.at_epoch[len(cls.at_epoch)] = L.params_sha256(L.trainable_state(model))
            return ev, cw, nm

        def export(model, base_mrr, best_mrr, toks, data, a, out):
            cls.pre_merge_names = sorted(n for n, _ in model.named_parameters() if "lora_" in n)
            cls.adapter_names = sorted(n for n, _ in model.named_parameters() if n.endswith("lora_A.default.weight"))
            ids = torch.tensor([[2, 5, 6, 7, 3]])
            model.eval()
            with torch.no_grad():
                cls.wrapped_cls = model(input_ids=ids, attention_mask=torch.ones_like(ids)).last_hidden_state[:, 0].numpy()
            return real_export(model, base_mrr, best_mrr, toks, data, a, out)

        with mock.patch.dict(os.environ, cls.world.env()), mock.patch.object(GF.W, "VARIANT", GF.FX.VARIANT), \
                mock.patch.object(TE, "dev_eval_all", eval_all), mock.patch.object(TE, "export_final", export):
            argv = ["--model", "cre", "--stage", "final", "--out", str(cls.run_out)] + LORA + ENC_NO_LR + \
                ["--names-dir", str(cls.names), "--select", "name", "--mrr-ref", "0.0"]
            cls.code = run_quiet(argv)
        cls.train = json.loads((cls.run_out / "train.json").read_text())
        cls.export = json.loads((cls.run_out / "export.json").read_text())

    def test_adapters_sit_on_all_five_module_kinds_in_every_layer(self):
        kinds = sorted({n.split(".lora_A")[0].rsplit(".", 1)[-1] for n in self.adapter_names})
        self.assertEqual(kinds, sorted(TE.CRE_LORA_TARGETS))
        self.assertEqual(len(self.adapter_names), 5 * T7.TINY_CRE["n_layer"])
        self.assertEqual(len([n for n in self.pre_merge_names if "lora_B" in n]), len(self.adapter_names))

    def test_the_selected_epoch_is_1_and_its_adapters_are_the_exported_ones(self):
        self.assertEqual(self.code, 0)
        self.assertEqual(self.train["selection"], {"rule": "name", "band": 0.01, "ref": 0.0, "inBand": True})
        self.assertEqual(json.loads((self.run_out / "result.json").read_text())["best"]["epoch"], 1)
        self.assertEqual(self.train["bestParamsSha256"], self.at_epoch[1])
        self.assertNotEqual(self.at_epoch[1], self.at_epoch[2])
        self.assertEqual(self.train["lastParamsSha256"], self.at_epoch[2])

    def test_the_saved_weights_are_the_merged_model_with_a_full_finetunes_names_and_no_lora(self):
        from safetensors.torch import load_file
        sd = load_file(str(self.run_out / "weights" / "model.safetensors"))
        want = {n for n, _ in self.tiny().named_parameters()}
        self.assertEqual(set(sd), want)
        self.assertFalse([k for k in sd if "lora" in k])
        self.assertEqual(self.export["weights"]["paramsSha256"], L.params_sha256(sd))
        # the adapters' hash is a different one: a LoRA final is checked against the merged model's
        self.assertNotEqual(self.export["weights"]["paramsSha256"], self.train["bestParamsSha256"])

    def test_the_merged_export_equals_the_wrapped_forward_and_the_weights_reload_into_a_plain_model(self):
        from safetensors.torch import load_file
        sess = self.X.ort_session(self.run_out / "onnx-fp32" / "model.onnx")
        ids = np.array([[2, 5, 6, 7, 3]])
        o = sess.run(None, {"input_ids": ids, "attention_mask": np.ones_like(ids)})[0][:, 0]
        np.testing.assert_allclose(self.wrapped_cls, o, atol=1e-5)
        m = self.tiny()
        L.load_trainable(m, load_file(str(self.run_out / "weights" / "model.safetensors")))
        with torch.no_grad():
            t = m(input_ids=torch.tensor(ids), attention_mask=torch.ones(1, 5, dtype=torch.long)).last_hidden_state[:, 0].numpy()
        np.testing.assert_allclose(t, self.wrapped_cls, atol=1e-5)
        base = self.tiny()
        with torch.no_grad():
            b = base(input_ids=torch.tensor(ids), attention_mask=torch.ones(1, 5, dtype=torch.long)).last_hidden_state[:, 0].numpy()
        self.assertFalse(np.allclose(b, t, atol=1e-5), "the adapters changed the model")
        self.assertTrue(self.export["cp"]["pass"])

    def test_cre_qat_job_of_the_final_accepts_the_merged_weights_hash(self):
        import make_jobs as MJ
        init = self.run_out.parent.parent
        with mock.patch.dict(os.environ, {k: v for k, v in os.environ.items() if k not in ("GM737_DATA",)}):
            toml = MJ.cre_qat_job(init, steps=3, route="cre2")
        self.assertIn(self.export["weights"]["paramsSha256"], toml)
        self.assertIn("$GM761_INIT/model.safetensors", toml)
        self.assertIn('name = "gm761-cre2-qat"', toml)
