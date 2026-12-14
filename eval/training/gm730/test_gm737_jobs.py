"""Tests of the GM-737 job guards (docs/design/GM-737-cre-finetune.md sections 3, 4 and 8,
items 7-11): budget.py's gm737 ledger ($8.00 cap, $9.50 hard stop) and the month rule of
every ledger, freeze.py's S4 and S1 for route cre, make_jobs.py's cre grid, final and qat
jobs, register_arms.py's cre base row, and snapshots.verify("cre"). stdlib only, except the
cre-qat job tests (torch and safetensors, skipped without them) and the snapshot test (the
pinned CodeRankEmbed snapshot under $GMESH_DATA/gm730/hf, skipped without it).

Run: python -m unittest discover -s eval/training/gm730 -p 'test_gm737_jobs.py'
"""

import contextlib
import datetime
import hashlib
import io
import json
import os
import shutil
import sys
import tempfile
import tomllib
import unittest
from pathlib import Path
from unittest import mock

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]
sys.path.insert(0, str(HERE))
import budget as B  # noqa: E402
import freeze as F  # noqa: E402
import make_jobs as MJ  # noqa: E402
import register_arms as R  # noqa: E402
import snapshots as S  # noqa: E402

CFG = {"max_attempts": 5, "root_volume_gb": 100, "ebs_gp3_usd_gb_month": 0.073}
RATE = 0.70  # + EBS 0.01/h: a 95-minute job (+ 5 x 5 boot) is 2 h, $1.42
GPU_CFG = tomllib.loads((REPO / "eval" / "gpu" / "config.toml").read_text())
DEC = datetime.datetime(2026, 12, 20, tzinfo=datetime.timezone.utc)
DATA_VARS = ("GMESH_DATA", "GM436_DATA", "GM456_DATA", "GM703_DATA", "GM730_DATA", "GM736_DATA", "GM737_DATA",
             "GM738_DATA", "GM730_HF")
FAMILY_SUFFIX = {"g5": "", "g6": "-g6", "g6e": "-g6e"}


def sha256_file(p):
    return hashlib.sha256(Path(p).read_bytes()).hexdigest()


class Case(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name).resolve()
        self.runs = self.root / "runs"
        self.runs.mkdir()

    def clean_data_env(self):
        """GMESH_DATA under the temp dir and no per-dataset override (job TOMLs then carry the
        `$GMESH_DATA/...` placeholders of the committed files)."""
        env = {k: v for k, v in os.environ.items() if k not in DATA_VARS}
        env["GMESH_DATA"] = str(self.root / "data")
        p = mock.patch.dict(os.environ, env, clear=True)
        p.start()
        self.addCleanup(p.stop)

    def spend(self, run, usd, start="2026-12-02T10:00:00Z"):
        d = self.runs / run
        d.mkdir()
        (d / "cost.json").write_text(json.dumps({"totalUsd": usd, "attempts": [{"start": start}]}))

    def job(self, name, minutes=95):
        p = self.root / f"{name}.toml"
        p.write_text(f'name = "{name}"\nmax_minutes = {minutes}\nmax_minutes_scope = "job"\n')
        return p

    def check(self, name, minutes=95, now=DEC):
        return B.check(self.job(name, minutes), self.runs, RATE, CFG, now=now)


# ---------------------------------------------------------------------------- budget (item 7)
class Ledger(Case):
    def test_gm737_ledger_is_its_own_runs_only_and_the_others_exclude_it(self):
        self.spend("gm730-jina-final-1", 7.00)
        self.spend("gm738-jabs-grid-1", 3.00)
        self.spend("gm737-cre-grid-1", 2.00)
        problems, info = self.check("gm737-cre-final")
        self.assertEqual(problems, [])
        self.assertEqual((info["ledger"], info["route"], info["spentTotal"]), ("gm737", "cre", 2.00))
        self.assertEqual(B.spent(self.runs, "gm737")[0], {"cre": 2.00})
        self.assertEqual(B.spent(self.runs, "gm738")[1], 3.00)
        self.assertEqual(B.spent(self.runs, "gm730")[1], 7.00)
        self.assertEqual(B.ledger_of("gm737-cre-qat-g6"), ("gm737", "cre"))

    def test_other_gm737_names_are_refused(self):
        for name in ("gm737-jina-grid", "gm730-cre-grid", "gm738-cre-grid"):
            with self.assertRaises(SystemExit):
                B.ledger_of(name)

    def test_cap_is_eight_dollars_including_the_jobs_worst_case(self):
        self.spend("gm737-cre-grid-1", 6.58)
        problems, info = self.check("gm737-cre-final")
        self.assertAlmostEqual(info["worstUsd"], 1.42)
        self.assertEqual(problems, [])
        self.spend("gm737-cre-grid-2", 0.01)
        problems, _ = self.check("gm737-cre-final")
        self.assertEqual(len(problems), 1)
        self.assertIn("cap $8.00", problems[0])

    def test_hard_stop_at_nine_fifty_refuses_even_a_free_job(self):
        self.spend("gm737-cre-grid-1", 9.50)
        free = dict(CFG, root_volume_gb=0)
        problems, info = B.check(self.job("gm737-cre-final", minutes=0), self.runs, 0.0, free, now=DEC)
        self.assertEqual(info["worstUsd"], 0.0)
        self.assertEqual([r["pass"] for r in info["rules"]][:2], [False, False])
        self.assertTrue(any("$9.50" in p for p in problems))
        self.spend("gm737-cre-grid-2", -0.01)
        problems, info = B.check(self.job("gm737-cre-final", minutes=0), self.runs, 0.0, free, now=DEC)
        self.assertEqual([r["pass"] for r in info["rules"]][:2], [False, True])

    def test_main_exits_refused_at_the_gm737_cap(self):
        self.spend("gm737-cre-grid-1", 7.00)
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            code = B.main(["check", "--job", str(self.job("gm737-cre-final")), "--runs", str(self.runs),
                           "--usd-per-hour", str(RATE)])
        self.assertEqual(code, B.REFUSED)
        self.assertIn("REFUSED", out.getvalue())


class MonthRule(Case):
    """Every ledger: refused when the month's pulled total + the job's worst case > $45, or when a
    run of the month (or of no known month) has no cost.json."""

    JOBS = ("gm737-cre-final", "gm730-jina-final", "gm738-jabs-final")

    def month_rules(self, info):
        return [r for r in info["rules"] if r["rule"].startswith("month")]

    def test_the_month_total_plus_worst_above_45_is_refused_on_every_ledger(self):
        self.spend("gm730-rr-grid-1", 43.58, "2026-12-01T00:10:00Z")  # 43.58 + 1.42 = 45.00: admitted
        self.spend("gm730-rr-grid-0", 30.00, "2026-11-30T23:59:00Z")  # last month: not counted
        for name in self.JOBS:
            with self.subTest(job=name):
                problems, info = self.check(name)
                self.assertEqual(info["monthTotal"], 43.58)
                self.assertTrue(all(r["pass"] for r in self.month_rules(info)), info["rules"])
        self.spend("gm738-jabs-grid-1", 0.01, "2026-12-19T00:00:00Z")
        for name in self.JOBS:
            with self.subTest(job=name):
                problems, info = self.check(name)
                self.assertEqual([r["pass"] for r in self.month_rules(info)], [False, True])
                self.assertTrue(any("$45.00" in p for p in problems), problems)

    def test_the_design_example_42_dollars_and_a_final_job_is_refused(self):
        self.spend("gm730-jina-final-1", 42.00, "2026-12-03T00:00:00Z")
        fam_job = self.root / "f.toml"
        fam_job.write_text('name = "gm737-cre-final"\nmax_minutes = 180\nmax_minutes_scope = "job"\n'
                           'instance_types = ["g5.xlarge"]\n')
        problems, info = B.check(fam_job, self.runs, None, GPU_CFG, now=DEC)
        self.assertEqual(round(info["worstUsd"], 2), 3.18)
        self.assertEqual([r["pass"] for r in info["rules"]][:2], [True, True])  # the ledger alone admits it
        self.assertEqual(len(problems), 1, problems)
        self.assertIn("month 2026-12", problems[0])

    def test_a_run_of_the_month_without_cost_json_is_refused_and_an_older_one_is_not(self):
        (self.runs / "gm730-jina-final-20261002T1000").mkdir()
        problems, info = self.check("gm737-cre-final")
        self.assertEqual(problems, [])
        self.assertEqual(info["monthUnknown"], [])
        (self.runs / "gm730-jina-final-20261201T0930").mkdir()
        problems, info = self.check("gm737-cre-final")
        self.assertEqual(info["monthUnknown"], ["gm730-jina-final-20261201T0930"])
        self.assertEqual([r["pass"] for r in self.month_rules(info)], [True, False])
        self.assertEqual(len(problems), 1)

    def test_a_run_without_cost_json_and_without_a_stamp_is_refused(self):
        (self.runs / "gm730-jina-final-x").mkdir()
        problems, info = self.check("gm737-cre-final")
        self.assertEqual(info["monthUnknown"], ["gm730-jina-final-x"])
        self.assertEqual(len(problems), 1)

    def test_the_ledger_rules_come_first_then_the_two_month_rules(self):
        _, info = self.check("gm737-cre-final")
        texts = [r["rule"] for r in info["rules"]]
        self.assertEqual(len(texts), 4)
        self.assertTrue(all(t.startswith("GM-737 ledger") for t in texts[:2]), texts)
        self.assertTrue(all(t.startswith("month 2026-12") for t in texts[2:]), texts)


class FamilyWorstCases(Case):
    """Section 4's worst cases with config.toml at the planning prices, and the S3 check of a
    real final TOML (LOW-5: a g6 final after a g6 grid)."""

    TABLE = {"cre-grid": (2.56, 2.95, 3.65), "cre-final": (3.18, 3.71, 4.46), "cre-qat": (1.78, 2.00, 2.65)}

    def test_worst_cases_equal_the_design_table(self):
        for job, want in self.TABLE.items():
            for fam, usd in zip(("g5", "g6", "g6e"), want):
                with self.subTest(job=job, family=fam):
                    types = MJ.FAMILIES[fam]["instance_types"] or GPU_CFG["instance_types"]
                    w = B.worst_usd({"max_minutes": MJ.scaled(MJ.MAX_MINUTES[job], fam)}, GPU_CFG,
                                    B.USD_PER_HOUR_BY_FAMILY[B.family_of({"instance_types": types}, GPU_CFG)])
                    self.assertEqual(round(w, 2), usd)

    def final_toml(self, family):
        self.clean_data_env()
        fc = self.root / "final_configs.json"
        if not fc.exists():
            fc.write_text(json.dumps({"cre": {"name": "full-lr1e-5-a0", "args": MJ.J_FROZEN, "s4": {"pass": True},
                                              "s1": {"pass": True}}}))
            fc.with_suffix(".sha256").write_text(sha256_file(fc) + "\n")
        p = self.root / f"final-{family}.toml"
        p.write_text(MJ.final_job("cre", fc, family=family))
        return p

    def test_a_g6_final_after_a_g6_grid_is_refused_past_the_cap(self):
        toml = self.final_toml("g6")
        self.assertEqual(tomllib.loads(toml.read_text())["name"], "gm737-cre-final-g6")
        _, info = B.check(toml, self.runs, None, GPU_CFG, now=DEC)
        worst = info["worstUsd"]
        self.assertEqual((info["family"], round(worst, 2)), ("g6", 3.71))
        self.spend("gm737-cre-grid-g6-20261203T0000", round(8.00 - worst - 0.005, 3))
        problems, _ = B.check(toml, self.runs, None, GPU_CFG, now=DEC)
        self.assertEqual(problems, [])
        self.spend("gm737-cre-grid-g6-20261203T0900", 0.01)
        problems, _ = B.check(toml, self.runs, None, GPU_CFG, now=DEC)
        self.assertEqual(len(problems), 1, problems)
        self.assertIn("cap $8.00", problems[0])


# ---------------------------------------------------------------------------- freeze (item 8)
def result(args, mrr, base):
    return {"route": "cre", "args": list(args), "best": {"epoch": 1, "mrr": mrr, "recall@10": 0.6},
            "base": {"mrr": base, "recall@10": 0.5}, "gain": {"mrr": mrr - base, "lower": 0.01, "upper": 0.1}}


class Freeze(Case):
    def run_dir(self, mrr, bases):
        d = self.root / f"run-{mrr}-{'-'.join(map(str, bases))}"
        for (name, args), base in zip(MJ.grid("cre"), bases):
            p = d / "out" / name / "result.json"
            p.parent.mkdir(parents=True)
            p.write_text(json.dumps(result(args, mrr, base)))
        return d

    def test_s4_is_js_dev_mrr_floor(self):
        self.assertTrue(F.s4("cre", result([], 0.5448, 0.47))["pass"])
        self.assertFalse(F.s4("cre", result([], 0.5447, 0.47))["pass"])
        self.assertTrue(F.s4("cre", result([], 0.60, 0.59))["pass"])  # the floor, not a gain over epoch 0
        self.assertEqual(F.s4("cre", result([], 0.5447, 0.47))["value"], 0.5447)

    def test_s1_needs_base_mrr(self):
        with self.assertRaises(SystemExit) as cm:
            F.select("cre", self.run_dir(0.56, (0.47, 0.47)))
        self.assertIn("--base-mrr", str(cm.exception.code))

    def test_s1_is_every_configs_epoch_0_within_0_003_of_c0(self):
        self.assertTrue(F.select("cre", self.run_dir(0.56, (0.473, 0.47)), base_mrr=0.47)["s1"]["pass"])
        e = F.select("cre", self.run_dir(0.56, (0.47, 0.4731)), base_mrr=0.47)
        self.assertFalse(e["s1"]["pass"])
        e = F.select("cre", self.run_dir(0.56, (0.469, 0.4725)), base_mrr=0.47)
        self.assertTrue(e["s1"]["pass"])
        self.assertAlmostEqual(e["s1"]["value"], 0.0025)  # the largest deviation, signed
        e = F.select("cre", self.run_dir(0.56, (0.4665, 0.4725)), base_mrr=0.47)
        self.assertFalse(e["s1"]["pass"])
        self.assertAlmostEqual(e["s1"]["value"], -0.0035)

    def freeze_main(self, run, base="0.47"):
        fc = self.root / "fc" / "final_configs.json"
        fc.parent.mkdir(exist_ok=True)
        with contextlib.redirect_stdout(io.StringIO()):
            rc = F.main(["--route", "cre", "--run", str(run), "--final", str(fc), "--base-mrr", base])
        return rc, fc

    def assert_no_final(self, fc, what):
        self.clean_data_env()
        with self.assertRaises(SystemExit) as cm:
            MJ.final_job("cre", fc)
        self.assertIn(what, str(cm.exception.code))

    def test_an_s4_stop_exits_2_and_make_jobs_writes_no_final(self):
        rc, fc = self.freeze_main(self.run_dir(0.50, (0.47, 0.47)))
        self.assertEqual(rc, 2)
        self.assertFalse(json.loads(fc.read_text())["cre"]["s4"]["pass"])
        self.assert_no_final(fc, "S4")

    def test_an_s1_stop_exits_2_and_make_jobs_writes_no_final(self):
        rc, fc = self.freeze_main(self.run_dir(0.56, (0.48, 0.47)))
        self.assertEqual(rc, 2)
        e = json.loads(fc.read_text())["cre"]
        self.assertTrue(e["s4"]["pass"])
        self.assertFalse(e["s1"]["pass"])
        self.assert_no_final(fc, "S1")

    def test_a_pass_exits_0_and_the_final_job_follows(self):
        rc, fc = self.freeze_main(self.run_dir(0.56, (0.47, 0.4729)))
        self.assertEqual(rc, 0)
        self.clean_data_env()
        self.assertIn('name = "gm737-cre-final"', MJ.final_job("cre", fc))


# ---------------------------------------------------------------------------- make_jobs (item 9)
class Jobs(Case):
    def setUp(self):
        super().setUp()
        self.clean_data_env()

    def test_the_grid_is_js_two_best_full_configs_at_alpha_0(self):
        self.assertEqual(MJ.grid("cre"), [
            ("full-lr1e-5-a0", ["--mode", "full", "--lr", "1e-5", "--tau", "0.05", "--alpha", "0"]),
            ("full-lr2e-5-a0", ["--mode", "full", "--lr", "2e-5", "--tau", "0.05", "--alpha", "0"])])
        self.assertEqual(MJ.grid("cre")[0][1], MJ.J_FROZEN)
        self.assertEqual(MJ.grid("cre", teacher=False), MJ.grid("cre"))

    def test_common_args_are_js_with_model_cre_and_seed_730(self):
        self.assertEqual(MJ.COMMON["jina"][:2], ["--model", "jina"])
        self.assertEqual(MJ.COMMON["cre"], ["--model", "cre"] + MJ.COMMON["jina"][2:])
        i = MJ.COMMON["cre"].index("--seed")
        self.assertEqual(MJ.COMMON["cre"][i + 1], "730")

    def test_generated_grid_tomls_equal_the_committed_ones(self):
        for fam, suffix in FAMILY_SUFFIX.items():
            with self.subTest(family=fam):
                committed = REPO / "eval" / "gpu" / "jobs" / f"gm737-cre-grid{suffix}.toml"
                self.assertEqual(MJ.grid_job("cre", family=fam), committed.read_text())

    def test_grid_toml_name_minutes_and_no_teacher_set(self):
        j = tomllib.loads(MJ.grid_job("cre"))
        self.assertEqual((j["name"], j["max_minutes"]), ("gm737-cre-grid", 140))
        for s in j["steps"]:
            self.assertEqual(s["args"][s["args"].index("--eta-limit-minutes") + 1], "125")
            self.assertNotIn("--export-minutes", s["args"])
            self.assertEqual(s["args"][:4], ["--stage", "grid", "--model", "cre"])
        names = [d["name"] for d in j["data"]]
        self.assertEqual(names, ["gm730-windows", "gm456-v0.4-full-gm730", "gm730-hf-cre"])
        for teacher in (True, False):
            self.assertNotIn("gm730-teacher", [d["name"] for d in MJ.data_sets("cre-grid", "cre", teacher)])

    def frozen(self, **entry):
        fc = self.root / "final_configs.json"
        fc.write_text(json.dumps({"cre": dict({"name": "full-lr1e-5-a0", "args": MJ.J_FROZEN, "s4": {"pass": True},
                                               "s1": {"pass": True}}, **entry),
                                  "jina": {"name": "full-lr1e-5-a0", "args": MJ.J_FROZEN, "s4": {"pass": True}}}))
        fc.with_suffix(".sha256").write_text(sha256_file(fc) + "\n")
        return fc

    def test_final_has_the_frozen_config_and_its_shuffled_control_with_export_minutes(self):
        j = tomllib.loads(MJ.final_job("cre", self.frozen()))
        self.assertEqual((j["name"], j["max_minutes"]), ("gm737-cre-final", 180))
        self.assertEqual([s["name"] for s in j["steps"]], ["final", "shuffled"])
        for s in j["steps"]:
            a = s["args"]
            self.assertEqual(a[a.index("--eta-limit-minutes") + 1], "150")
            self.assertEqual(a[a.index("--export-minutes") + 1], str(MJ.CRE_FINAL_EXPORT_MINUTES))
            self.assertEqual(a[a.index("--model") + 1], "cre")
        self.assertEqual(j["steps"][1]["args"][:4], ["--stage", "final", "--control", "shuffled"])
        self.assertEqual(MJ.CRE_FINAL_EXPORT_MINUTES, 36)
        self.assertNotIn("gm730-teacher", [d["name"] for d in j["data"]])

    def test_a_jina_final_has_no_export_minutes(self):
        j = tomllib.loads(MJ.final_job("jina", self.frozen()))
        self.assertTrue(all("--export-minutes" not in s["args"] for s in j["steps"]))

    def test_final_refuses_a_failed_s4_or_s1(self):
        for entry, what in (({"s4": {"pass": False}}, "S4"), ({"s1": {"pass": False}}, "S1")):
            with self.subTest(what=what), self.assertRaises(SystemExit) as cm:
                MJ.final_job("cre", self.frozen(**entry))
            self.assertIn(what, str(cm.exception.code))

    def test_final_tomls_per_family_scale_the_minutes(self):
        fc = self.frozen()
        for fam in ("g6", "g6e"):
            j = tomllib.loads(MJ.final_job("cre", fc, family=fam))
            self.assertEqual(j["name"], f"gm737-cre-final-{fam}")
            self.assertEqual(j["max_minutes"], MJ.scaled(180, fam))

    def test_prefix_of_a_job(self):
        self.assertEqual([MJ.prefix(j) for j in ("cre-grid", "cre-qat", "jabs-final", "jina-grid", "rr-qat")],
                         ["gm737", "gm737", "gm738", "gm730", "gm730"])
        self.assertEqual(MJ.ROUTES, ("rr", "jina", "gte"))

    def test_main_grid_writes_one_gm737_toml_per_family(self):
        out = self.root / "jobs"
        with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
            for fam in FAMILY_SUFFIX:
                MJ.main(["grid", "--route", "cre", "--family", fam, "--out-dir", str(out)])
        self.assertEqual(sorted(p.name for p in out.iterdir()),
                         ["gm737-cre-grid-g6.toml", "gm737-cre-grid-g6e.toml", "gm737-cre-grid.toml"])


try:
    import torch
    from safetensors.torch import save_file
    import trainlib as L
except ImportError:  # pragma: no cover
    torch = None


@unittest.skipIf(torch is None, "torch or safetensors is not installed (GM-730 venv)")
class CreQatJob(Case):
    def setUp(self):
        super().setUp()
        self.clean_data_env()
        self.run = self.root / "gm737-cre-final-x-20261203T0000"
        final = self.run / "out" / "final"
        (final / "weights").mkdir(parents=True)
        sd = {"a.weight": torch.arange(6, dtype=torch.float32).reshape(2, 3), "b.bias": torch.ones(3)}
        save_file(sd, str(final / "weights" / "model.safetensors"))
        self.sha = L.params_sha256(sd)
        (final / "train.json").write_text(json.dumps({"bestParamsSha256": self.sha}))

    def main(self, *extra, out=None):
        out = out or self.root / "jobs"
        with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
            MJ.main(["qat", "--route", "cre", "--init-run", str(self.run), "--out-dir", str(out)] + list(extra))
        return out

    def test_default_steps_and_the_qat_args_per_family(self):
        out = self.main()
        for fam in ("g6", "g6e"):
            self.main("--family", fam, out=out)
        self.assertEqual(sorted(p.name for p in out.iterdir()),
                         ["gm737-cre-qat-g6.toml", "gm737-cre-qat-g6e.toml", "gm737-cre-qat.toml"])
        for fam, suffix in FAMILY_SUFFIX.items():
            j = tomllib.loads((out / f"gm737-cre-qat{suffix}.toml").read_text())
            self.assertEqual(j["max_minutes"], MJ.scaled(90, fam))
            [step] = j["steps"]
            a = step["args"]
            self.assertEqual(a[:2], ["--model", "cre"])
            for flag, want in (("--stage", "qat"), ("--init-weights", "$GM737_INIT/model.safetensors"),
                               ("--init-sha256", self.sha), ("--steps", "3380"), ("--lr", "1e-5"), ("--batch", "32"),
                               ("--seed", "737"), ("--eta-limit-minutes", str(MJ.scaled(82, fam)))):
                self.assertEqual(a[a.index(flag) + 1], want, flag)
            self.assertNotIn("--bf16", a)
            ds = {d["name"]: d for d in j["data"]}
            self.assertEqual(sorted(ds), sorted(["gm730-windows", "gm456-v0.4-full-gm730", "gm730-hf-cre",
                                                 "gm737-cre-final-weights"]))
            self.assertEqual((ds["gm737-cre-final-weights"]["env"], ds["gm737-cre-final-weights"]["include"]),
                             ("GM737_INIT", ["model.safetensors"]))

    def test_steps_given_are_passed(self):
        j = tomllib.loads((self.main("--steps", "5") / "gm737-cre-qat.toml").read_text())
        a = j["steps"][0]["args"]
        self.assertEqual(a[a.index("--steps") + 1], "5")

    def test_zero_steps_are_refused(self):
        with self.assertRaises(SystemExit):
            self.main("--steps", "0")

    def test_missing_files_and_a_foreign_weights_file_are_refused(self):
        final = self.run / "out" / "final"
        save_file({"a.weight": torch.zeros(2, 3), "b.bias": torch.ones(3)}, str(final / "weights" / "model.safetensors"))
        with self.assertRaises(SystemExit) as cm:
            self.main()
        self.assertIn("bestParamsSha256", str(cm.exception.code))
        (final / "train.json").unlink()
        with self.assertRaises(SystemExit) as cm:
            self.main()
        self.assertIn("missing", str(cm.exception.code))
        self.assertFalse((self.root / "jobs").exists() and any((self.root / "jobs").iterdir()))

    def test_qat_without_route_is_still_the_rr_path(self):
        with mock.patch.object(MJ, "qat_job", return_value="rr\n") as rr, \
                mock.patch.object(MJ, "cre_qat_job") as cre, mock.patch.object(MJ, "write"):
            with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
                MJ.main(["qat", "--init-run", str(self.run), "--out-dir", str(self.root / "jobs")])
        rr.assert_called_once()
        cre.assert_not_called()


# ---------------------------------------------------------------------------- register_arms (item 11)
CRE_ROW = "coderankembed-int8sq-structured"


class Register(Case):
    def setUp(self):
        super().setUp()
        env = mock.patch.dict(os.environ, {"GM730_DATA": str(self.root / "data")})
        env.start()
        self.addCleanup(env.stop)
        real = R.row_of((REPO / "eval" / "embedding" / "v2" / "variants.toml").read_text(), CRE_ROW)
        self.real = real
        self.base_dir = self.root / "base"
        self.base_dir.mkdir()
        (self.base_dir / "tokenizer.json").write_bytes(b'{"tok": 1}')
        row = dict(real, model_dir=str(self.base_dir))
        self.variants = self.root / "variants.toml"
        self.variants.write_text("[[variant]]\n" + "".join(f"{k} = {R.toml_value(v)}\n" for k, v in row.items()))
        self.src = self.root / "src"
        self.src.mkdir()
        (self.src / "model.onnx").write_bytes(b"onnx bytes")
        shutil.copyfile(self.base_dir / "tokenizer.json", self.src / "tokenizer.json")

    def new_row(self, name):
        return next(v for v in tomllib.loads(self.variants.read_text())["variant"] if v["name"] == name)

    def test_a_gm737_row_clones_the_cre_int8_rows_spec(self):
        self.assertEqual(R.BASE_ROW["cre"], CRE_ROW)
        R.register_embed("gm737-cre-full-int8sq-structured", "cre", self.src, "quality", variants=self.variants)
        row = self.new_row("gm737-cre-full-int8sq-structured")
        want = {"pooling": "cls", "dimension": 768, "max_tokens": 1024, "token_type_ids": False,
                "query_prefix": "Represent this query for searching relevant code: ", "text": "structured"}
        self.assertEqual({k: row[k] for k in want}, want)
        self.assertEqual({k: row[k] for k in want}, {k: self.real[k] for k in want})
        for k in ("hf_repo", "revision", "onnx_file"):
            self.assertNotIn(k, row)
        self.assertEqual((row["role"], row["arm"]), ("quality", "model"))

    def test_a_tokenizer_unlike_the_base_rows_is_refused(self):
        (self.src / "tokenizer.json").write_bytes(b'{"tok": 2}')
        with self.assertRaises(SystemExit) as cm:
            R.register_embed("gm737-cre-full-int8sq-structured", "cre", self.src, "quality", variants=self.variants)
        self.assertIn("differs from the base row", str(cm.exception.code))
        self.assertNotIn("gm737-cre-full", self.variants.read_text())

    def test_names_need_a_known_prefix(self):
        with self.assertRaises(SystemExit):
            R.register_embed("gm739-cre-x", "cre", self.src, "quality", variants=self.variants)


# ---------------------------------------------------------------------------- snapshots (item 10)
REAL_CRE = (Path(os.environ.get("GMESH_DATA", "~/Projects/ClaudeProjects/.data/g-mesh/g-mesh-data")).expanduser()
            / "gm730" / "hf" / f"CodeRankEmbed@{S.PINS['cre'][1]}")


class Snapshot(Case):
    def test_every_cre_pin_is_a_sha256_and_there_is_no_code_entry(self):
        repo, rev, pins, optional = S.PINS["cre"]
        self.assertEqual((repo, rev), ("nomic-ai/CodeRankEmbed", "3c4b60807d71f79b43f3c4363786d9493691f8b1"))
        for f in ("modeling_hf_nomic_bert.py", "configuration_hf_nomic_bert.py", "config.json", "tokenizer.json",
                  "model.safetensors"):
            self.assertRegex(pins[f], r"^[0-9a-f]{64}$", f)
        self.assertNotIn("cre", S.CODE)

    @unittest.skipUnless((REAL_CRE / "MANIFEST.sha256.txt").is_file(), f"no pinned cre snapshot at {REAL_CRE}")
    def test_verify_refuses_a_tampered_code_file(self):
        hf = self.root / "hf"
        dest = hf / REAL_CRE.name
        dest.mkdir(parents=True)
        for f in REAL_CRE.iterdir():
            if f.name == "model.safetensors":
                (dest / f.name).symlink_to(f)
            else:
                shutil.copyfile(f, dest / f.name)
        with mock.patch.dict(os.environ, {"GM730_HF": str(hf)}):
            self.assertEqual(S.path_of("cre"), dest)
            self.assertEqual(S.verify("cre"), [])
            for name in ("modeling_hf_nomic_bert.py", "configuration_hf_nomic_bert.py"):
                with self.subTest(file=name):
                    keep = (dest / name).read_bytes()
                    (dest / name).write_bytes(keep + b"\n# planted\n")
                    bad = S.verify("cre")
                    self.assertTrue(any(b.startswith(f"{name}:") and "pinned" in b for b in bad), bad)
                    (dest / name).write_bytes(keep)
            self.assertEqual(S.verify("cre"), [])
            out = io.StringIO()
            with contextlib.redirect_stdout(out), contextlib.redirect_stderr(io.StringIO()):
                try:
                    rc = S.main(["verify", "cre"])
                except SystemExit as e:
                    rc = e.code
            self.assertIn(rc, (0, None))


if __name__ == "__main__":
    unittest.main()
