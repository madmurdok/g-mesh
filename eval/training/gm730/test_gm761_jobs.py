"""Tests of the GM-761 job guards (docs/design/GM-761-round2.md sections 4, 5, 10 and 12): make_jobs.py's
route cre2 (grid, final and qat TOMLs; route cre unchanged; cre_qat_job's hash for a LoRA final),
budget.py's gm761 ledger, freeze.py's cre2 selection, S1 and S4, and register_arms.py's gm761- arm names.
Pure Python plus torch and safetensors for the cre-qat hash tests (skipped without them).

Run: python -m pytest eval/training/gm730/test_gm761_jobs.py
"""

import contextlib
import io
import json
import shutil
import sys
import tomllib
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import test_gm737_jobs as T37  # noqa: E402
from test_gm737_jobs import B, F, MJ, R, REPO, sha256_file  # noqa: E402

torch, save_file, L = T37.torch, getattr(T37, "save_file", None), getattr(T37, "L", None)
JOBS = REPO / "eval" / "gpu" / "jobs"
SUFFIX = T37.FAMILY_SUFFIX
LORA_TARGETS = ["--lora-targets", "Wqkv,out_proj,fc11,fc12,fc2"]


def quiet():
    s = contextlib.ExitStack()
    s.enter_context(contextlib.redirect_stdout(io.StringIO()))
    s.enter_context(contextlib.redirect_stderr(io.StringIO()))
    return s


def opt(args, flag):
    return args[args.index(flag) + 1]


# ---------------------------------------------------------------------------- make_jobs: route cre2
class Cre2Grid(T37.Case):
    def test_the_grid_is_full_lr1e5_and_lora_r16_lr2e4_on_nomicberts_five_names(self):
        grid = MJ.grid("cre2")
        self.assertEqual([n for n, _ in grid], ["full-lr1e-5-names", "lora-r16-lr2e-4-names"])
        self.assertEqual(dict(grid)["full-lr1e-5-names"], MJ.J_FROZEN)
        self.assertEqual(dict(grid)["lora-r16-lr2e-4-names"],
                         ["--mode", "lora", "--rank", "16"] + LORA_TARGETS + ["--lr", "2e-4", "--tau", "0.05", "--alpha", "0"])
        self.assertEqual(MJ.CRE_LORA_TARGETS.split(","), ["Wqkv", "out_proj", "fc11", "fc12", "fc2"])

    def test_the_toml_carries_the_names_data_set_the_select_name_flags_and_no_teacher(self):
        j = tomllib.loads(MJ.grid_job("cre2"))
        self.assertEqual((j["name"], j["max_minutes"]), ("gm761-cre2-grid", 180))
        self.assertEqual([s["name"] for s in j["steps"]], ["full-lr1e-5-names", "lora-r16-lr2e-4-names"])
        for s in j["steps"]:
            a = s["args"]
            self.assertEqual(a[:2], ["--stage", "grid"])
            self.assertEqual((opt(a, "--model"), opt(a, "--names-dir"), opt(a, "--select"), opt(a, "--mrr-ref"),
                              opt(a, "--mrr-band"), opt(a, "--eta-limit-minutes")),
                             ("cre", "$GM761_NAMES", "name", "0.56357", "0.010", "160"))
            self.assertNotIn("--teacher", " ".join(a))
        ds = {d["name"]: d for d in j["data"]}
        self.assertEqual(sorted(ds), sorted(["gm730-windows", "gm456-v0.4-full-gm730", "gm761-names-v1", "gm730-hf-cre"]))
        self.assertEqual((ds["gm761-names-v1"]["env"], ds["gm761-names-v1"]["include"]),
                         ("GM761_NAMES", ["train.jsonl", "dev.jsonl", "manifest.json"]))

    def test_the_toml_is_per_family_scaled_and_equals_the_committed_one(self):
        for fam, suffix in SUFFIX.items():
            with self.subTest(family=fam):
                text = MJ.grid_job("cre2", family=fam)
                self.assertEqual(text, (JOBS / f"gm761-cre2-grid{suffix}.toml").read_text())
                self.assertEqual(tomllib.loads(text)["max_minutes"], MJ.scaled(180, fam))

    def test_route_cre_tomls_are_byte_identical_to_the_committed_ones(self):
        for fam, suffix in SUFFIX.items():
            with self.subTest(family=fam):
                self.assertEqual(MJ.grid_job("cre", family=fam), (JOBS / f"gm737-cre-grid{suffix}.toml").read_text())
        self.assertEqual(MJ.COMMON["cre"], ["--model", "cre"] + MJ.COMMON["jina"][2:])
        self.assertNotIn("--names-dir", MJ.COMMON["cre"])

    def test_the_minutes_tables_hold_the_design_values(self):
        for job, (mx, eta) in {"cre2-grid": (180, 160), "cre2-final": (230, 200), "cre2-qat": (90, 82)}.items():
            self.assertEqual((MJ.MAX_MINUTES[job], MJ.ETA_LIMIT_MINUTES[job]), (mx, eta), job)

    def test_job_names_land_in_the_gm761_ledger_by_prefix(self):
        self.assertEqual(MJ.prefix("cre2-grid"), "gm761")
        self.assertEqual((MJ.prefix("cre-grid"), MJ.prefix("jabs-grid"), MJ.prefix("jina-grid")),
                         ("gm737", "gm738", "gm730"))
        self.clean_data_env()
        out = self.root / "jobs"
        with quiet():
            MJ.main(["grid", "--route", "cre2", "--out-dir", str(out)])
            MJ.main(["grid", "--route", "cre2", "--family", "g6e", "--out-dir", str(out)])
        self.assertEqual(sorted(p.name for p in out.iterdir()), ["gm761-cre2-grid-g6e.toml", "gm761-cre2-grid.toml"])


class Cre2FinalAndQat(T37.Case):
    def frozen(self, args=None):
        self.clean_data_env()
        fc = self.root / "final_configs.json"
        fc.write_text(json.dumps({"cre2": {"name": "lora-r16-lr2e-4-names", "s4": {"pass": True}, "s1": {"pass": True},
                                           "args": args or dict(MJ.grid("cre2"))["lora-r16-lr2e-4-names"]}}))
        fc.with_suffix(".sha256").write_text(sha256_file(fc) + "\n")
        return fc

    def test_final_has_the_final_and_shuffled_steps_with_the_frozen_args_and_the_names_flags(self):
        j = tomllib.loads(MJ.final_job("cre2", self.frozen()))
        self.assertEqual((j["name"], j["max_minutes"]), ("gm761-cre2-final", 230))
        self.assertEqual([s["name"] for s in j["steps"]], ["final", "shuffled"])
        for s in j["steps"]:
            a = s["args"]
            self.assertEqual(opt(a, "--mode"), "lora")
            self.assertEqual(opt(a, "--lora-targets"), "Wqkv,out_proj,fc11,fc12,fc2")
            self.assertEqual((opt(a, "--names-dir"), opt(a, "--select"), opt(a, "--eta-limit-minutes")),
                             ("$GM761_NAMES", "name", "200"))
            self.assertIn("--export-minutes", a)
        self.assertEqual(opt(j["steps"][1]["args"], "--control"), "shuffled")
        self.assertNotIn("--control", j["steps"][0]["args"])

    def test_a_final_job_needs_the_frozen_entry_and_its_sidecar_hash(self):
        fc = self.frozen()
        fc.write_text(fc.read_text() + " ")
        with self.assertRaises(SystemExit) as cm:
            MJ.final_job("cre2", fc)
        self.assertIn("sha256", str(cm.exception.code))


@unittest.skipIf(torch is None, "torch or safetensors is not installed (GM-730 venv)")
class CreQatJobOfALoraFinal(T37.Case):
    """cre_qat_job (behaviour 22): a LoRA final's start weights are the merged model, whose hash is
    export.weights.paramsSha256, not bestParamsSha256 (the adapters)."""

    def setUp(self):
        super().setUp()
        self.clean_data_env()
        self.merged = {"a.weight": torch.arange(6, dtype=torch.float32).reshape(2, 3), "b.bias": torch.ones(3)}
        self.merged_sha = L.params_sha256(self.merged)
        self.adapter_sha = "ad" * 32
        self.run = self.root / "gm761-cre2-final-x-20261215T0000"

    def write_final(self, mode, weights=None, export_sha="unset", best=None):
        final = self.run / "out" / "final"
        shutil.rmtree(self.run, ignore_errors=True)
        (final / "weights").mkdir(parents=True)
        save_file(weights or self.merged, str(final / "weights" / "model.safetensors"))
        tj = {"config": {"mode": mode}, "bestParamsSha256": self.adapter_sha if best is None else best}
        if export_sha != "absent":
            tj["export"] = {"weights": {"paramsSha256": self.merged_sha if export_sha == "unset" else export_sha}}
        (final / "train.json").write_text(json.dumps(tj))

    def job(self, route="cre2"):
        with quiet():
            return MJ.cre_qat_job(self.run, steps=7, route=route)

    def test_a_lora_final_is_accepted_when_the_merged_weights_hash_equals_the_export_hash(self):
        self.write_final("lora")
        text = self.job()
        a = tomllib.loads(text)["steps"][0]["args"]
        self.assertEqual(opt(a, "--init-sha256"), self.merged_sha)
        self.assertEqual(opt(a, "--init-weights"), "$GM761_INIT/model.safetensors")
        self.assertEqual(tomllib.loads(text)["name"], "gm761-cre2-qat")
        ds = {d["name"]: d for d in tomllib.loads(text)["data"]}
        self.assertEqual(ds["gm761-cre2-final-weights"]["env"], "GM761_INIT")

    def test_the_same_directory_with_mode_full_is_refused_for_the_adapter_hash_mismatch(self):
        self.write_final("lora")
        self.job()
        self.write_final("full")
        with self.assertRaises(SystemExit) as cm:
            self.job()
        self.assertIn("bestParamsSha256", str(cm.exception.code))

    def test_a_lora_final_with_foreign_weights_or_no_export_hash_is_refused(self):
        self.write_final("lora", weights={"a.weight": torch.zeros(2, 3), "b.bias": torch.ones(3)})
        with self.assertRaises(SystemExit) as cm:
            self.job()
        self.assertIn("export.weights.paramsSha256", str(cm.exception.code))
        self.write_final("lora", export_sha="absent")
        with self.assertRaises(SystemExit) as cm:
            self.job()
        self.assertIn("no export.weights.paramsSha256", str(cm.exception.code))

    def test_a_full_final_keeps_the_best_params_check_and_its_message(self):
        self.write_final("full", best=self.merged_sha, export_sha="absent")
        self.assertIn(self.merged_sha, self.job())
        self.write_final("full", best="00" * 32, export_sha=self.merged_sha)
        with self.assertRaises(SystemExit) as cm:
            self.job()
        self.assertIn("!= train.json bestParamsSha256", str(cm.exception.code))
        self.write_final("full", export_sha="absent", best="")
        with self.assertRaises(SystemExit) as cm:
            self.job()
        self.assertIn("no bestParamsSha256", str(cm.exception.code))

    def test_route_cre_start_still_uses_the_gm737_names(self):
        self.write_final("full", best=self.merged_sha)
        text = self.job(route="cre")
        self.assertEqual(tomllib.loads(text)["name"], "gm737-cre-qat")
        self.assertIn("$GM737_INIT/model.safetensors", text)

    def test_main_routes_qat_cre2_to_the_cre2_job(self):
        self.write_final("lora")
        out = self.root / "jobs"
        with quiet():
            MJ.main(["qat", "--route", "cre2", "--init-run", str(self.run), "--steps", "5", "--out-dir", str(out)])
        self.assertEqual([p.name for p in out.iterdir()], ["gm761-cre2-qat.toml"])

    def test_route_cre3_qat_uses_the_cre3_final_weights_and_job_name(self):
        self.write_final("full", best=self.merged_sha)
        text = self.job(route="cre3")
        j = tomllib.loads(text)
        self.assertEqual(j["name"], "gm761-cre3-qat")
        ds = {d["name"]: d for d in j["data"]}
        self.assertEqual(ds["gm761-cre3-final-weights"]["env"], "GM761_INIT")
        self.assertIn("$GM761_INIT/model.safetensors", text)

    def test_main_routes_qat_cre3_to_the_cre3_job(self):
        self.write_final("full", best=self.merged_sha)
        out = self.root / "jobs"
        with quiet():
            MJ.main(["qat", "--route", "cre3", "--init-run", str(self.run), "--steps", "5", "--out-dir", str(out)])
        self.assertEqual([p.name for p in out.iterdir()], ["gm761-cre3-qat.toml"])


# ---------------------------------------------------------------------------- make_jobs: route cre3 (fallback G)
CRE3_FINAL = REPO / "eval" / "training" / "gm761" / "final_configs_cre3.json"


class Cre3Final(T37.Case):
    def final(self):
        self.clean_data_env()
        return tomllib.loads(MJ.final_job("cre3", CRE3_FINAL))

    def test_the_committed_final_configs_sidecar_is_the_files_sha256(self):
        sidecar = CRE3_FINAL.with_suffix(".sha256")
        self.assertEqual(sidecar.read_text().split(), [sha256_file(CRE3_FINAL), CRE3_FINAL.name])

    def test_the_committed_entry_is_the_cre2_grids_full_lr1e5_config_kept_at_epoch_1(self):
        e = json.loads(CRE3_FINAL.read_text())["cre3"]
        self.assertEqual((e["name"], e["epoch"]), ("full-lr1e-5-names", 1))
        self.assertEqual(e["args"], dict(MJ.grid("cre2"))["full-lr1e-5-names"])
        self.assertEqual(e["reproduce"], {"mrrTol": 0.003, "nameMrrTol": 0.01})
        self.assertTrue(e["s4"]["pass"] and e["s1"]["pass"])

    def test_the_final_job_steps_are_cre2s_grid_args_with_a_fixed_epoch_1_and_no_name_band(self):
        j = self.final()
        self.assertEqual((j["name"], j["max_minutes"]), ("gm761-cre3-final", 230))
        self.assertEqual([s["name"] for s in j["steps"]], ["final", "shuffled"])
        cre2 = dict(MJ.grid("cre2"))["full-lr1e-5-names"]
        for s in j["steps"]:
            a = s["args"]
            self.assertEqual((opt(a, "--model"), opt(a, "--names-dir"), opt(a, "--select"), opt(a, "--epoch"),
                              opt(a, "--eta-limit-minutes")), ("cre", "$GM761_NAMES", "fixed", "1", "200"))
            self.assertNotIn("--mrr-ref", a)
            self.assertNotIn("--mrr-band", a)
            for i in range(0, len(cre2), 2):
                self.assertEqual(opt(a, cre2[i]), cre2[i + 1], cre2[i])
            self.assertIn("--export-minutes", a)
        self.assertEqual(opt(j["steps"][1]["args"], "--control"), "shuffled")
        self.assertNotIn("--control", j["steps"][0]["args"])

    def test_the_names_data_set_and_the_gm761_header_are_carried(self):
        self.clean_data_env()
        text = MJ.final_job("cre3", CRE3_FINAL)
        j = tomllib.loads(text)
        ds = {d["name"]: d for d in j["data"]}
        self.assertIn("gm761-names-v1", ds)
        self.assertEqual(ds["gm761-names-v1"]["env"], "GM761_NAMES")
        self.assertIn("GM-761", text.splitlines()[0])

    def test_the_final_job_refuses_a_sidecar_mismatch(self):
        self.clean_data_env()
        fc = self.root / "final_configs_cre3.json"
        fc.write_text(CRE3_FINAL.read_text())
        fc.with_suffix(".sha256").write_text("0" * 64 + "  final_configs_cre3.json\n")
        with self.assertRaises(SystemExit) as cm:
            MJ.final_job("cre3", fc)
        self.assertIn("sha256", str(cm.exception.code))

    def test_cre3_time_limits_and_ledger_prefix(self):
        for job, (mx, eta) in {"cre3-final": (230, 200), "cre3-qat": (90, 82)}.items():
            self.assertEqual((MJ.MAX_MINUTES[job], MJ.ETA_LIMIT_MINUTES[job]), (mx, eta), job)
        self.assertEqual(MJ.prefix("cre3-final"), "gm761")

    def test_cre2_final_keeps_the_name_selection_args(self):
        self.assertEqual(opt(MJ.COMMON["cre2"], "--select"), "name")
        self.assertNotIn("--epoch", MJ.COMMON["cre2"])

    def test_grid_still_refuses_route_cre3_and_qat_accepts_it(self):
        with quiet(), self.assertRaises(SystemExit):
            MJ.grid("cre3")
        self.assertIn("cre3", MJ.CRE_ROUTES)
        self.assertIn("cre3", MJ.ALL_ROUTES)


# ---------------------------------------------------------------------------- budget: ledger gm761
class Gm761Ledger(T37.Case):
    def test_cre2_jobs_and_runs_are_the_gm761_ledger_and_the_others_exclude_them(self):
        self.assertEqual(B.ledger_of("gm761-cre2-grid-g6"), ("gm761", "cre2"))
        self.spend("gm761-cre2-grid-1", 2.00)
        self.spend("gm737-cre-grid-1", 3.00)
        self.spend("gm730-jina-final-1", 4.00)
        problems, info = self.check("gm761-cre2-final")
        self.assertEqual(problems, [])
        self.assertEqual((info["ledger"], info["route"], info["spentTotal"]), ("gm761", "cre2", 2.00))
        self.assertEqual(B.spent(self.runs, "gm737")[1], 3.00)
        self.assertEqual(B.spent(self.runs, "gm730")[1], 4.00)

    def test_cre3_jobs_and_runs_share_cre2s_ledger_and_cap(self):
        self.assertEqual(B.GM761_ROUTES, ("cre2", "cre3"))
        self.assertEqual(B.ledger_of("gm761-cre3-final-g6"), ("gm761", "cre3"))
        self.spend("gm761-cre2-grid-1", 6.00)
        self.spend("gm761-cre3-final-1", 0.50)
        problems, info = self.check("gm761-cre3-final")
        self.assertEqual((info["ledger"], info["route"], info["spentTotal"]), ("gm761", "cre3", 6.50))
        self.assertEqual(problems, [])
        self.spend("gm761-cre2-final-1", 0.50)
        problems, _ = self.check("gm761-cre3-final")
        self.assertTrue(any("GM-761 ledger" in p and "cap $8.00" in p for p in problems), problems)
        self.assertEqual(B.LEDGER_CAPS["gm761"], ("GM-761", 8.00, 9.50))

    def test_cre3_spend_counts_against_a_cre2_job_too(self):
        self.spend("gm761-cre3-final-1", 9.50)
        free = dict(T37.CFG, root_volume_gb=0)
        problems, info = B.check(self.job("gm761-cre2-qat", minutes=0), self.runs, 0.0, free, now=T37.DEC)
        self.assertEqual(info["spentTotal"], 9.50)
        self.assertTrue(any("$9.50" in p for p in problems))

    def test_other_gm761_names_are_refused_and_the_go_ledger_has_no_route(self):
        for name in ("gm761-cre-grid", "gm761-jina-grid", "gm737-cre2-grid", "gm761go-cre2-grid", "gm761go-go-grid"):
            with self.assertRaises(SystemExit, msg=name):
                B.ledger_of(name)
        self.assertEqual(B.LEDGER_ROUTES["gm761go"], ())
        self.assertEqual(B.LEDGER_CAPS["gm761"], ("GM-761", 8.00, 9.50))
        self.assertEqual(B.LEDGER_CAPS["gm761go"], ("GM-761 Go", 3.00, 4.00))

    def test_the_gm761_job_is_refused_past_eight_dollars_including_its_worst_case(self):
        self.spend("gm761-cre2-grid-1", 6.58)
        problems, info = self.check("gm761-cre2-final")
        self.assertAlmostEqual(info["worstUsd"], 1.42)
        self.assertEqual(problems, [])
        self.spend("gm761-cre2-grid-2", 0.01)
        problems, _ = self.check("gm761-cre2-final")
        self.assertEqual(len(problems), 1)
        self.assertIn("GM-761 ledger", problems[0])
        self.assertIn("cap $8.00", problems[0])

    def test_hard_stop_at_nine_fifty_refuses_even_a_free_job(self):
        self.spend("gm761-cre2-grid-1", 9.50)
        free = dict(T37.CFG, root_volume_gb=0)
        problems, info = B.check(self.job("gm761-cre2-final", minutes=0), self.runs, 0.0, free, now=T37.DEC)
        self.assertEqual([r["pass"] for r in info["rules"]][:2], [False, False])
        self.assertTrue(any("$9.50" in p for p in problems))

    def test_the_month_rule_counts_gm761_runs(self):
        self.spend("gm761-cre2-grid-1", 7.00, "2026-12-02T00:00:00Z")
        self.spend("gm730-rr-grid-1", 36.60, "2026-12-03T00:00:00Z")
        _, info = self.check("gm761-cre2-final")
        self.assertAlmostEqual(info["monthTotal"], 43.60)


# ---------------------------------------------------------------------------- freeze: route cre2
GRID = dict(MJ.grid("cre2"))
FULL_CFG, LORA_CFG = "full-lr1e-5-names", "lora-r16-lr2e-4-names"


def history(*rows):
    return [{"epoch": i, "mrr": m, "nameMrr": n, "nameTop1": n / 2, "nameN": 10} for i, (m, n) in enumerate(rows)]


class Cre2Freeze(T37.Case):
    BASE_MRR, BASE_NAME = 0.45697, 0.20

    def run_dir(self, full, lora, bases=(0.45697, 0.45697), name="run"):
        d = self.root / name
        for cfg, hist, base in zip((FULL_CFG, LORA_CFG), (full, lora), bases):
            out = d / "out" / cfg
            out.mkdir(parents=True)
            best = max(hist[1:], key=lambda h: h["mrr"])
            (out / "result.json").write_text(json.dumps({
                "route": "cre2", "args": GRID[cfg], "best": {"epoch": best["epoch"], "mrr": best["mrr"], "recall@10": 0.6},
                "base": {"mrr": base, "recall@10": 0.5}, "gain": {"mrr": 0.1, "lower": 0.01, "upper": 0.2}}))
            (out / "train.json").write_text(json.dumps({"history": hist}))
        return d

    def select(self, run, **kw):
        kw = dict(base_mrr=self.BASE_MRR, base_name_mrr=self.BASE_NAME, **kw)
        return F.select_cre2(run, **kw)

    def test_the_winner_is_the_highest_dev_name_mrr_among_epochs_from_1_within_the_mrr_band(self):
        full = history((0.9, 0.99), (0.56, 0.30), (0.5540, 0.50))      # epoch 0 never counts; epoch 2 in band
        lora = history((0.9, 0.99), (0.57, 0.40), (0.5500, 0.90))      # epoch 2 is below 0.56357 - 0.010
        e = self.select(self.run_dir(full, lora))
        self.assertEqual((e["name"], e["epoch"], e["args"]), (FULL_CFG, 2, GRID[FULL_CFG]))
        self.assertEqual((e["best"]["nameMrr"], e["mrrRef"], e["band"]), (0.50, 0.56357, 0.010))
        self.assertTrue(e["s4"]["pass"] and e["s1"]["pass"])
        self.assertFalse(e["teacher"])

    def test_the_band_edge_is_inclusive_and_just_below_it_is_out(self):
        edge = 0.56357 - 0.010
        e = self.select(self.run_dir(history((0.5, 0.0), (edge, 0.5)), history((0.5, 0.0), (edge - 1e-6, 0.9))))
        self.assertEqual(e["name"], FULL_CFG)

    def test_ties_go_to_the_higher_mrr_then_the_config_name_then_the_earlier_epoch(self):
        c = F.cre2_candidates({FULL_CFG: {"history": history((0, 0), (0.56, 0.4), (0.57, 0.4))},
                               LORA_CFG: {"history": history((0, 0), (0.58, 0.4), (0.57, 0.4))}}, 0.56357)
        self.assertEqual([(n, h["epoch"]) for n, h in c], [(LORA_CFG, 1), (FULL_CFG, 2), (LORA_CFG, 2), (FULL_CFG, 1)])
        c = F.cre2_candidates({LORA_CFG: {"history": history((0, 0), (0.57, 0.4), (0.57, 0.4))},
                               FULL_CFG: {"history": history((0, 0), (0.57, 0.4))}}, 0.56357)
        self.assertEqual([(n, h["epoch"]) for n, h in c], [(FULL_CFG, 1), (LORA_CFG, 1), (LORA_CFG, 2)])

    def test_s4_passes_only_when_the_name_mrr_is_strictly_above_the_base(self):
        run = self.run_dir(history((0.5, 0.0), (0.56, 0.20)), history((0.5, 0.0), (0.56, 0.10)))
        self.assertFalse(self.select(run)["s4"]["pass"])  # 0.20 is not > 0.20
        self.assertTrue(F.select_cre2(run, self.BASE_MRR, 0.1999)["s4"]["pass"])
        self.assertEqual(self.select(run)["s4"]["value"], 0.20)

    def test_no_eligible_epoch_gives_an_entry_that_fails_s4_and_names_no_config(self):
        run = self.run_dir(history((0.5, 0.0), (0.50, 0.9)), history((0.5, 0.0), (0.52, 0.9)))
        e = self.select(run)
        self.assertEqual((e["name"], e["args"], e["best"]), (None, None, None))
        self.assertFalse(e["s4"]["pass"])
        self.assertIn("none", e["s4"]["rule"])

    def test_s1_is_every_configs_epoch_0_within_0_003_of_c0(self):
        ok = self.select(self.run_dir(history((0.5, 0.0), (0.56, 0.3)), history((0.5, 0.0), (0.56, 0.3)),
                                      bases=(0.45697 + 0.003, 0.45697 - 0.003)))
        self.assertTrue(ok["s1"]["pass"])
        bad = self.select(self.run_dir(history((0.5, 0.0), (0.56, 0.3)), history((0.5, 0.0), (0.56, 0.3)),
                                       bases=(0.45697, 0.45697 + 0.0031), name="bad"))
        self.assertFalse(bad["s1"]["pass"])

    def test_both_base_numbers_are_required(self):
        run = self.run_dir(history((0.5, 0.0), (0.56, 0.3)), history((0.5, 0.0), (0.56, 0.3)))
        for kw in ({"base_mrr": None, "base_name_mrr": 0.2}, {"base_mrr": 0.45, "base_name_mrr": None}):
            with self.assertRaises(SystemExit) as cm:
                F.select_cre2(run, **kw)
            self.assertIn("--base-name-mrr", str(cm.exception.code))

    def test_a_missing_config_or_args_unlike_the_grids_are_refused(self):
        run = self.run_dir(history((0.5, 0.0), (0.56, 0.3)), history((0.5, 0.0), (0.56, 0.3)))
        shutil.rmtree(run / "out" / LORA_CFG)
        with self.assertRaises(SystemExit) as cm:
            self.select(run)
        self.assertIn("missing", str(cm.exception.code))
        run = self.run_dir(history((0.5, 0.0), (0.56, 0.3)), history((0.5, 0.0), (0.56, 0.3)), name="r2")
        p = run / "out" / FULL_CFG / "result.json"
        r = json.loads(p.read_text())
        r["args"] = ["--mode", "full", "--lr", "2e-5"]
        p.write_text(json.dumps(r))
        with self.assertRaises(SystemExit) as cm:
            self.select(run)
        self.assertIn("differ from the grid's", str(cm.exception.code))

    def freeze_main(self, run, *extra):
        fc = self.root / "fc" / "final_configs.json"
        fc.parent.mkdir(exist_ok=True)
        with quiet():
            rc = F.main(["--route", "cre2", "--run", str(run), "--final", str(fc), "--base-mrr", str(self.BASE_MRR),
                         "--base-name-mrr", str(self.BASE_NAME)] + list(extra))
        return rc, fc

    def test_a_pass_exits_0_and_the_cre2_final_job_follows(self):
        rc, fc = self.freeze_main(self.run_dir(history((0.5, 0.0), (0.56, 0.30)), history((0.5, 0.0), (0.56, 0.25))))
        self.assertEqual(rc, 0)
        self.clean_data_env()
        self.assertIn('name = "gm761-cre2-final"', MJ.final_job("cre2", fc))

    def test_an_s4_stop_exits_2_and_make_jobs_writes_no_final_job(self):
        rc, fc = self.freeze_main(self.run_dir(history((0.5, 0.0), (0.56, 0.10)), history((0.5, 0.0), (0.56, 0.10))))
        self.assertEqual(rc, 2)
        self.clean_data_env()
        with self.assertRaises(SystemExit) as cm:
            MJ.final_job("cre2", fc)
        self.assertIn("S4", str(cm.exception.code))

    def test_no_eligible_epoch_exits_2_without_a_final_job(self):
        rc, fc = self.freeze_main(self.run_dir(history((0.5, 0.0), (0.4, 0.9)), history((0.5, 0.0), (0.4, 0.9))))
        self.assertEqual(rc, 2)
        self.assertIsNone(json.loads(fc.read_text())["cre2"]["name"])

    def test_a_route_is_never_frozen_twice(self):
        run = self.run_dir(history((0.5, 0.0), (0.56, 0.30)), history((0.5, 0.0), (0.56, 0.25)))
        _, fc = self.freeze_main(run)
        with self.assertRaises(SystemExit) as cm:
            self.freeze_main(run)
        self.assertIn("already frozen", str(cm.exception.code))


# ---------------------------------------------------------------------------- register_arms
class Gm761Arms(T37.Register):
    def test_a_gm761_arm_name_is_accepted_and_cloned_from_the_cre_row(self):
        self.assertIn("gm761-", R.EMBED_PREFIXES)
        R.register_embed("gm761-cre2-int8sq-structured", "cre", self.src, "quality", variants=self.variants)
        row = self.new_row("gm761-cre2-int8sq-structured")
        self.assertEqual((row["pooling"], row["role"]), ("cls", "quality"))
        R.register_embed("gm761-cre2-shuf-int8sq-structured", "cre", self.src, "informational", variants=self.variants)
        self.assertEqual(self.new_row("gm761-cre2-shuf-int8sq-structured")["role"], "informational")

    def test_other_prefixes_stay_refused(self):
        for name in ("gm762-cre2-x", "gm76-cre2-x", "cre2-gm761-x"):
            with self.assertRaises(SystemExit, msg=name):
                R.register_embed(name, "cre", self.src, "quality", variants=self.variants)


if __name__ == "__main__":
    unittest.main()
