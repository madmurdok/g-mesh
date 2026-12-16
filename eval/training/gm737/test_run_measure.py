"""Tests of run_measure.sh, the GM-737 laptop side (docs/design/GM-737-cre-finetune.md
sections 4 and 5; section 8 item 13): the quantisation chain of `quant` (Q1 -> Q1b -> Q2 ->
the cre-qat TOMLs; Q3 with --qat-run gates the higher of plain s7 and R1, both against the
fine-tuned fp32), `freeze` (a STOP writes no final TOML; each family's TOML budget-checked),
`pre` (C-R1, C-R2, the committed grid TOMLs) and the einops pin check.

The script runs under bash from a copy at <tmp>/eval/training/gm737/ whose eval/training/gm730
and eval/embedding are links to the real ones, so $JOBS (<tmp>/eval/gpu/jobs) is the temp
dir's. PY and PYQ are stand-ins (stub_py, stub_pyq below): they answer the GPU-side, torch and
ORT calls from a scenario JSON, log every call, and pass every other call (jget, best_of, the
C-P2 and recipe.json heredocs, make_jobs grid) to this Python, which needs the gm730 venv's
torch 2.2.2 / transformers 4.48.3 / numpy 1.26.4 check only through the stand-in. Needs bash,
einops at the requirements.txt pin and Python 3.11.

Run: python -m unittest discover -s eval/training/gm737 -p 'test_run_measure.py'
"""

import json
import os
import shutil
import subprocess
import sys
import tempfile
import tomllib
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]
SCRIPT = HERE / "run_measure.sh"
FAMILY_SUFFIX = {"g5": "", "g6": "-g6", "g6e": "-g6e"}
MODEL_DIR = "coderankembed-int8-sq-s7"

STUB_PY = r'''#!{python}
import json, os, sys
from pathlib import Path
argv = sys.argv[1:]
scen = json.loads(Path(os.environ["STUB_SCEN"]).read_text())
def log(kind, **kw):
    with open(os.environ["STUB_LOG"], "a") as f:
        f.write(json.dumps(dict(kw, tool="py", kind=kind, argv=argv)) + "\n")
def real():
    os.execv(sys.executable, [sys.executable] + argv)
def flag(name, default=None):
    return argv[argv.index(name) + 1] if name in argv else default
if argv[:1] == ["-c"] and "import torch" in argv[1]:
    sys.exit(0)
script = Path(argv[0]).name if argv else ""
if script == "budget.py":
    job = Path(flag("--job")).name
    rc = scen.get("budget", {{}}).get(job, 0)
    log("budget", job=job, rc=rc)
    print(f"budget {{job}}: {{'ok' if rc == 0 else 'REFUSED'}}")
    sys.exit(rc)
if script == "freeze.py":
    log("freeze")
    print("cre: winner full-lr1e-5-a0 dev MRR 0.5600; S4 ...")
    sys.exit(scen.get("freeze", 0))
if script == "snapshots.py":
    log("snapshots")
    sys.exit(0)
if script == "make_jobs.py":
    cmd, fam = argv[1], flag("--family", "g5")
    log("make_jobs", cmd=cmd, family=fam)
    if cmd == "grid":
        real()
    out = Path(flag("--out-dir"))
    out.mkdir(parents=True, exist_ok=True)
    name = "gm737-cre-" + ("final" if cmd == "final" else "qat") + {{"g5": "", "g6": "-g6", "g6e": "-g6e"}}[fam]
    (out / f"{{name}}.toml").write_text(f'name = "{{name}}"\n')
    sys.exit(0)
if argv[:1] == ["-"] and len(argv) > 3 and argv[2].endswith("gm703"):
    d = scen.get("cr1", 1e-6)
    log("cr1")
    Path(argv[5]).write_text(json.dumps({{"cr1": {{"maxCosDist": d, "tol": 1e-4, "pass": d <= 1e-4}},
                                         "c0": {{"mrr": 0.60}}, "baseInt8": {{"mrr": 0.59}}}}))
    sys.exit(0)
if argv[:1] == ["-"] and len(argv) == 3 and argv[2].endswith("/cr2/fp32"):
    sys.stdin.read()
    log("cr2-export")
    Path(argv[2]).mkdir(parents=True, exist_ok=True)
    sys.exit(0)
if argv[:1] == ["-"] and len(argv) > 3 and argv[2].endswith("devmrr-args"):
    sys.stdin.read()
    res = {{}}
    for p in argv[5:]:
        if "{model_dir}" in p:
            res[p] = scen.get("int8", {{}}).get(Path(p).parents[1].name, 0.60)
        else:
            res[p] = 0.60
    res["devQueries"] = 16
    Path(argv[3]).write_text(json.dumps(res))
    log("devmrr", onnx=argv[5:])
    sys.exit(0)
real()
'''

STUB_PYQ = r'''#!{python}
import json, os, sys
from pathlib import Path
argv = sys.argv[1:]
scen = json.loads(Path(os.environ["STUB_SCEN"]).read_text())
def log(kind, **kw):
    with open(os.environ["STUB_LOG"], "a") as f:
        f.write(json.dumps(dict(kw, tool="pyq", kind=kind, argv=argv)) + "\n")
def flag(name, default=None):
    return argv[argv.index(name) + 1] if name in argv else default
if argv[:2] == ["-I", "-"]:
    sys.stdin.read()
    log("plain", fp32=argv[3], ref=argv[5])
    Path(argv[4]).write_text(json.dumps({{"recipe": "plain s7", "median": scen["plain"]}}))
    sys.exit(0)
step, work = Path(flag("--models")).name, Path(flag("--work"))
work.mkdir(parents=True, exist_ok=True)
common = dict(step=step, fp32=flag("--fp32-dir"), ref=flag("--ref-fp32-dir"))
if "--sweep" in argv:
    alphas = [float(x) for x in flag("--sweep").split(",")]
    meds = scen.get("sweep", {{}}).get(step, {{}})
    rows = [{{"alpha": a, "median": meds.get(str(a), 0.99)}} for a in alphas]
    best = max(rows, key=lambda r: r["median"])["alpha"]
    (work / "sweep-s7.json").write_text(json.dumps({{"best_alpha": best, "rows": rows}}))
    log("sweep", alphas=alphas, **common)
    sys.exit(0)
if "--export" in argv:
    d = Path(flag("--models")) / "{model_dir}"
    d.mkdir(parents=True, exist_ok=True)
    (d / "model.onnx").write_bytes(b"int8")
    log("export", alpha=flag("--alpha"), plain="--plain" in argv, exclude=flag("--exclude-file"), **common)
    sys.exit(0)
if "--gate" in argv:
    rc = scen.get("gate", {{}}).get(step, 0)
    med = scen.get("gatemed", {{}}).get(step, 0.995)
    (work / "gate-s7.json").write_text(json.dumps({{"ok": rc == 0, "Q-D": {{"coderankembed": {{"median": med, "p1": 0.95}}}},
                                                   "size": {{"bytes": 139000000}}}}))
    log("gate", rc=rc, **common)
    sys.exit(rc)
if "--sensitivity" in argv:
    log("sensitivity", alpha=flag("--alpha"), **common)
    sys.exit(0)
if "--greedy" in argv:
    (work / "exclude-s7.json").write_text(json.dumps(["/encoder/layers.0/mlp/fc2/MatMul"]))
    log("greedy", alpha=flag("--alpha"), **common)
    sys.exit(scen.get("greedy", 0))
log("unknown")
sys.exit(2)
'''


def write_exe(path, text):
    path.write_text(text)
    path.chmod(0o755)


class Script(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        tree = self.root / "repo" / "eval"
        (tree / "training" / "gm737").mkdir(parents=True)
        shutil.copyfile(SCRIPT, tree / "training" / "gm737" / "run_measure.sh")
        (tree / "training" / "gm730").symlink_to(REPO / "eval" / "training" / "gm730")
        (tree / "embedding").symlink_to(REPO / "eval" / "embedding")
        self.jobs = tree / "gpu" / "jobs"
        self.jobs.mkdir(parents=True)
        self.script = tree / "training" / "gm737" / "run_measure.sh"
        bins = self.root / "bin"
        bins.mkdir()
        self.py, self.pyq = bins / "py", bins / "pyq"
        write_exe(self.py, STUB_PY.format(python=sys.executable, model_dir=MODEL_DIR))
        write_exe(self.pyq, STUB_PYQ.format(python=sys.executable, model_dir=MODEL_DIR))
        self.out = self.root / "out"
        self.out.mkdir()
        self.log = self.root / "calls.jsonl"
        self.scen_path = self.root / "scen.json"
        self.scen = {}
        self.extra_env = {}

    # ---- fixtures ----------------------------------------------------------------------
    def s0(self, ok=True):
        (self.out / "s0.json").write_text(json.dumps({"pass": ok, "c0": {"mrr": 0.60}, "baseInt8": {"mrr": 0.59}}))

    def final_run(self):
        run = self.root / "gm737-cre-final-x-20261204T0000"
        for step in ("final", "shuffled"):
            d = run / "out" / step
            (d / "onnx-fp32").mkdir(parents=True)
            (d / "onnx-fp32" / "model.onnx").write_bytes(b"fp32")
            (d / "export.json").write_text(json.dumps({"cp": {"pass": True}, "cp2": {"pass": True, "signalOnly": True}}))
        return run

    def qat_run(self):
        run = self.root / "gm737-cre-qat-x-20261205T0000"
        d = run / "out" / "qat" / "onnx-fp32"
        d.mkdir(parents=True)
        (d / "model.onnx").write_bytes(b"qat fp32")
        return run

    # ---- running -----------------------------------------------------------------------
    def run_script(self, *args):
        self.scen_path.write_text(json.dumps(self.scen))
        env = {"PATH": "/usr/bin:/bin:/usr/sbin:/sbin", "HOME": str(self.root), "GM737_CAFFEINATED": "1",
               "PY": str(self.py), "PYQ": str(self.pyq), "GMESH_DATA": str(self.root / "data"),
               "GM737_OUT": str(self.out), "STUB_SCEN": str(self.scen_path), "STUB_LOG": str(self.log),
               "PYTHONDONTWRITEBYTECODE": "1", **self.extra_env}
        r = subprocess.run(["bash", str(self.script)] + list(args), env=env, capture_output=True, text=True, timeout=300)
        self.summary = (self.out / "summary.txt").read_text() if (self.out / "summary.txt").exists() else ""
        self.calls = [json.loads(x) for x in self.log.read_text().splitlines()] if self.log.exists() else []
        return r

    def assert_ok(self, r):
        self.assertEqual(r.returncode, 0, f"{r.stdout}\n{r.stderr}\n{self.summary}")
        self.assertNotIn("FAILED", self.summary)

    def recipe_calls(self, kind, step=None):
        return [c for c in self.calls if c["tool"] == "pyq" and c["kind"] == kind and (step is None or c["step"] == step)]

    def recipe_json(self):
        p = self.out / "quant" / "recipe.json"
        return json.loads(p.read_text()) if p.exists() else None

    def make_jobs_calls(self, cmd):
        return [c for c in self.calls if c["kind"] == "make_jobs" and c["cmd"] == cmd]


# ---------------------------------------------------------------------------- quant: Q1 -> Q1b -> Q2 -> QAT
class QuantBase(Script):
    def setUp(self):
        super().setUp()
        self.s0()
        self.run = self.final_run()
        self.fin = str(self.run / "out" / "final" / "onnx-fp32")

    def quant(self, *extra):
        return self.run_script("quant", "--run", str(self.run), *extra)

    def sweep(self, step, best_alpha, best=0.990, other=0.980):
        alphas = ("0.8", "0.9") if step == "q1b" else ("0.3", "0.4", "0.5", "0.6", "0.7")
        self.scen.setdefault("sweep", {})[step] = {a: (best if a == best_alpha else other) for a in alphas}


class Quant(QuantBase):
    def test_q1_pass_stops_the_chain(self):
        self.sweep("q1", "0.5")
        r = self.quant()
        self.assert_ok(r)
        self.assertEqual(self.recipe_json()["step"], "q1")
        self.assertEqual((self.recipe_json()["alpha"], self.recipe_json()["recipe"]), (0.5, "R1 s7"))
        self.assertEqual([c["alpha"] for c in self.recipe_calls("export", "q1")], ["0.5"])
        for step in ("q1b", "q2"):
            self.assertEqual([c for c in self.calls if c.get("step") == step], [], step)
        self.assertEqual(self.recipe_calls("sensitivity") + self.recipe_calls("greedy"), [])
        self.assertEqual(self.make_jobs_calls("qat"), [])
        self.assertEqual([(c["alpha"], c["plain"], c["fp32"]) for c in self.recipe_calls("export", "shuffled")],
                         [("0.5", False, str(self.run / "out" / "shuffled" / "onnx-fp32"))])
        self.assertIn("quant done", self.summary)

    def test_q1_sweeps_the_five_alphas_on_the_fine_tuned_fp32_and_its_c_p2_uses_it(self):
        self.sweep("q1", "0.5")
        self.assert_ok(self.quant())
        [sw] = self.recipe_calls("sweep", "q1")
        self.assertEqual((sw["alphas"], sw["fp32"]), ([0.3, 0.4, 0.5, 0.6, 0.7], self.fin))
        dev = [c for c in self.calls if c["kind"] == "devmrr"]
        self.assertEqual(dev[0]["onnx"], [f"{self.fin}/model.onnx",
                                          str(self.out / "quant" / "q1" / MODEL_DIR / "model.onnx")])
        cp2 = json.loads((self.out / "quant" / "cp2-q1.json").read_text())
        self.assertAlmostEqual(cp2["floor"], 0.60 - (0.01 + 0.01))

    def test_a_q1_miss_at_the_edge_alpha_sweeps_q1b_and_gates_a_better_alpha(self):
        self.sweep("q1", "0.7", best=0.990)
        self.sweep("q1b", "0.8", best=0.991)
        self.scen["gate"] = {"q1": 3}
        r = self.quant()
        self.assert_ok(r)
        [sw] = self.recipe_calls("sweep", "q1b")
        self.assertEqual(sw["alphas"], [0.8, 0.9])
        self.assertEqual([c["alpha"] for c in self.recipe_calls("export", "q1b")], ["0.8"])
        self.assertEqual(len(self.recipe_calls("gate", "q1b")), 1)
        self.assertEqual((self.recipe_json()["step"], self.recipe_json()["alpha"]), ("q1b", 0.8))
        self.assertEqual(self.recipe_calls("sensitivity"), [])

    def test_q1b_not_above_the_edge_alpha_is_not_gated_and_q2_runs_at_the_edge(self):
        self.sweep("q1", "0.7", best=0.990)
        self.sweep("q1b", "0.8", best=0.990)  # equal, not above
        self.scen["gate"] = {"q1": 3}
        r = self.quant()
        self.assert_ok(r)
        self.assertEqual(self.recipe_calls("export", "q1b") + self.recipe_calls("gate", "q1b"), [])
        self.assertEqual([c["alpha"] for c in self.recipe_calls("sensitivity", "q2")], ["0.7"])
        self.assertEqual([c["alpha"] for c in self.recipe_calls("export", "q2")], ["0.7"])
        rj = self.recipe_json()
        self.assertEqual((rj["step"], rj["alpha"]), ("q2", 0.7))
        self.assertEqual(rj["excludeFile"], str(self.out / "quant" / "q2-exclude.json"))
        [sh] = self.recipe_calls("export", "shuffled")
        self.assertEqual((sh["alpha"], sh["exclude"]), ("0.7", rj["excludeFile"]))

    def test_a_q1_miss_below_the_edge_skips_q1b_and_runs_q2_at_the_best_alpha(self):
        self.sweep("q1", "0.5")
        self.scen["gate"] = {"q1": 3}
        r = self.quant()
        self.assert_ok(r)
        self.assertEqual(self.recipe_calls("sweep", "q1b"), [])
        self.assertEqual([c["alpha"] for c in self.recipe_calls("greedy", "q2")], ["0.5"])
        self.assertEqual([c["exclude"] for c in self.recipe_calls("export", "q2")],
                         [str(self.out / "quant" / "q2-exclude.json")])
        self.assertEqual(self.recipe_json()["step"], "q2")
        self.assertEqual(self.make_jobs_calls("qat"), [])

    def test_a_c_p2_miss_alone_is_a_q1_miss(self):
        self.sweep("q1", "0.5")
        self.scen["int8"] = {"q1": 0.579}  # floor 0.58
        r = self.quant()
        self.assert_ok(r)
        self.assertEqual(self.recipe_json()["step"], "q2")
        self.assertIn("C-P2 MISS", self.summary)

    def q2_miss(self):
        self.sweep("q1", "0.5")
        self.scen["gate"] = {"q1": 3, "q2": 3}

    def test_a_q2_miss_writes_the_qat_tomls_with_the_default_steps(self):
        self.q2_miss()
        r = self.quant()
        self.assert_ok(r)
        self.assertIsNone(self.recipe_json())
        calls = self.make_jobs_calls("qat")
        self.assertEqual(sorted(c["family"] for c in calls), ["g5", "g6", "g6e"])
        for c in calls:
            self.assertNotIn("--steps", c["argv"])
            self.assertEqual(c["argv"][c["argv"].index("--route") + 1], "cre")
            self.assertEqual(c["argv"][c["argv"].index("--init-run") + 1], str(self.run))
        self.assertEqual(sorted(p.name for p in self.jobs.iterdir()),
                         ["gm737-cre-qat-g6.toml", "gm737-cre-qat-g6e.toml", "gm737-cre-qat.toml"])
        self.assertEqual(sorted(c["job"] for c in self.calls if c["kind"] == "budget"),
                         ["gm737-cre-qat-g6.toml", "gm737-cre-qat-g6e.toml", "gm737-cre-qat.toml"])
        self.assertIn("make_jobs default steps", self.summary)
        self.assertEqual(self.recipe_calls("export", "shuffled"), [])

    def test_qat_steps_are_passed_to_make_jobs(self):
        self.q2_miss()
        self.assert_ok(self.quant("--qat-steps", "7"))
        for c in self.make_jobs_calls("qat"):
            self.assertEqual(c["argv"][c["argv"].index("--steps") + 1], "7")

    def test_gm737_no_qat_turns_a_q1_q2_miss_into_stop_exit_3_with_no_qat_toml(self):
        self.q2_miss()
        self.extra_env["GM737_NO_QAT"] = "the soup run X"
        r = self.quant()
        self.assertEqual(r.returncode, 3, f"{r.stdout}\n{r.stderr}\n{self.summary}")
        self.assertIn("STOP Q1-Q2 missed: QAT is not supported for the soup run X (owner question); no QAT TOML staged",
                      self.summary)
        self.assertNotIn("FAILED", self.summary)
        self.assertEqual(self.make_jobs_calls("qat"), [])
        self.assertEqual(list(self.jobs.iterdir()), [])
        self.assertIsNone(self.recipe_json())
        self.assertEqual(self.recipe_calls("export", "shuffled"), [])

    def test_gm737_no_qat_changes_nothing_when_a_step_passes(self):
        self.extra_env["GM737_NO_QAT"] = "x"
        self.sweep("q1", "0.5")
        self.assert_ok(self.quant())
        self.assertEqual(self.recipe_json()["step"], "q1")
        self.sweep("q1", "0.5")
        self.scen["gate"] = {"q1": 3}  # Q1 misses, Q2 passes
        self.recipe_json_path = self.out / "quant" / "recipe.json"
        self.recipe_json_path.unlink()
        self.assert_ok(self.quant())
        self.assertEqual(self.recipe_json()["step"], "q2")
        self.assertEqual(self.make_jobs_calls("qat"), [])

    def test_an_empty_gm737_no_qat_is_unset(self):
        self.q2_miss()
        self.extra_env["GM737_NO_QAT"] = ""
        self.assert_ok(self.quant())
        self.assertEqual(sorted(c["family"] for c in self.make_jobs_calls("qat")), ["g5", "g6", "g6e"])

    def test_a_refused_qat_toml_is_not_installed(self):
        self.q2_miss()
        self.scen["budget"] = {"gm737-cre-qat-g6e.toml": 3}
        (self.jobs / "gm737-cre-qat-g6e.toml").write_text('name = "stale"\n')
        self.assert_ok(self.quant())
        self.assertEqual(sorted(p.name for p in self.jobs.iterdir()), ["gm737-cre-qat-g6.toml", "gm737-cre-qat.toml"])
        self.assertIn("gm737-cre-qat-g6e.toml(rc=3)", self.summary)

    def test_no_qat_toml_admitted_fails_with_nothing_installed(self):
        self.q2_miss()
        self.scen["budget"] = {f"gm737-cre-qat{s}.toml": 3 for s in FAMILY_SUFFIX.values()}
        r = self.quant()
        self.assertNotEqual(r.returncode, 0)
        self.assertEqual(list(self.jobs.iterdir()), [])
        self.assertIn("FAILED", self.summary)

    def test_a_failed_c_p_on_the_instance_stops_before_q1(self):
        (self.run / "out" / "shuffled" / "export.json").write_text(json.dumps({"cp": {"pass": False}}))
        r = self.quant()
        self.assertNotEqual(r.returncode, 0)
        self.assertEqual(self.recipe_calls("sweep"), [])
        self.assertIn("C-P failed", self.summary)


class QuantQ3(QuantBase):
    """--qat-run: Q3 quantises the QAT'd fp32 against the fine-tuned fp32 (MED-1, MED-2)."""

    def setUp(self):
        super().setUp()
        self.qrun = self.qat_run()
        self.qfp = str(self.qrun / "out" / "qat" / "onnx-fp32")
        self.sweep("q3", "0.5", best=0.990)

    def q3(self):
        return self.quant("--qat-run", str(self.qrun))

    def test_plain_s7_above_r1_is_gated_and_shipped_with_the_shuffled_control_plain(self):
        self.scen["plain"] = 0.9905
        r = self.q3()
        self.assert_ok(r)
        [ex] = self.recipe_calls("export", "q3")
        self.assertEqual((ex["plain"], ex["alpha"]), (True, None))
        rj = self.recipe_json()
        self.assertEqual((rj["step"], rj["recipe"], rj["alpha"]), ("q3", "plain s7", None))
        [sh] = self.recipe_calls("export", "shuffled")
        self.assertEqual((sh["plain"], sh["alpha"]), (True, None))
        self.assertEqual(self.recipe_calls("sweep", "q1"), [])

    def test_a_tie_goes_to_r1(self):
        self.scen["plain"] = 0.990
        self.assert_ok(self.q3())
        [ex] = self.recipe_calls("export", "q3")
        self.assertEqual((ex["plain"], ex["alpha"]), (False, "0.5"))
        self.assertEqual((self.recipe_json()["recipe"], self.recipe_json()["alpha"]), ("R1 s7", 0.5))
        [sh] = self.recipe_calls("export", "shuffled")
        self.assertEqual((sh["plain"], sh["alpha"]), (False, "0.5"))

    def test_every_q3_measurement_is_against_the_fine_tuned_fp32(self):
        self.scen["plain"] = 0.980
        self.assert_ok(self.q3())
        q3 = [c for c in self.calls if c["tool"] == "pyq" and c.get("step") == "q3"]
        self.assertEqual(sorted(c["kind"] for c in q3), ["export", "gate", "sweep"])
        for c in q3:
            self.assertEqual((c["fp32"], c["ref"]), (self.qfp, self.fin), c["kind"])
        [pl] = self.recipe_calls("plain")
        self.assertEqual((pl["fp32"], pl["ref"]), (self.qfp, self.fin))
        dev = [c for c in self.calls if c["kind"] == "devmrr"]
        self.assertEqual(dev[-1]["onnx"], [f"{self.fin}/model.onnx",
                                           str(self.out / "quant" / "q3" / MODEL_DIR / "model.onnx")])

    def test_a_q3_miss_is_stop_q4(self):
        self.scen["plain"] = 0.980
        self.scen["gate"] = {"q3": 3}
        r = self.q3()
        self.assert_ok(r)
        self.assertIn("STOP Q4", self.summary)
        self.assertIsNone(self.recipe_json())
        self.assertEqual(self.recipe_calls("export", "shuffled"), [])


# ---------------------------------------------------------------------------- freeze
class Freeze(Script):
    def setUp(self):
        super().setUp()
        self.s0()
        self.run = self.root / "gm737-cre-grid-x-20261203T0000"
        self.run.mkdir()

    def test_a_freeze_stop_writes_no_final_toml(self):
        self.scen["freeze"] = 2
        r = self.run_script("freeze", "--run", str(self.run))
        self.assert_ok(r)
        self.assertIn("freeze cre: STOP", self.summary)
        self.assertEqual(self.make_jobs_calls("final"), [])
        self.assertEqual(list(self.jobs.iterdir()), [])

    def test_each_familys_final_toml_is_budget_checked_and_only_the_admitted_installed(self):
        self.scen["budget"] = {"gm737-cre-final-g6.toml": 3}
        (self.jobs / "gm737-cre-final-g6.toml").write_text('name = "stale"\n')
        r = self.run_script("freeze", "--run", str(self.run))
        self.assert_ok(r)
        self.assertEqual(sorted(c["family"] for c in self.make_jobs_calls("final")), ["g5", "g6", "g6e"])
        self.assertEqual(sorted(p.name for p in self.jobs.iterdir()), ["gm737-cre-final-g6e.toml", "gm737-cre-final.toml"])
        self.assertIn("gm737-cre-final-g6.toml(rc=3)", self.summary)

    def test_no_final_toml_admitted_fails(self):
        self.scen["budget"] = {f"gm737-cre-final{s}.toml": 3 for s in FAMILY_SUFFIX.values()}
        r = self.run_script("freeze", "--run", str(self.run))
        self.assertNotEqual(r.returncode, 0)
        self.assertEqual(list(self.jobs.iterdir()), [])
        self.assertIn("FAILED", self.summary)

    def test_freeze_needs_a_passing_s0(self):
        self.s0(ok=False)
        r = self.run_script("freeze", "--run", str(self.run))
        self.assertNotEqual(r.returncode, 0)
        self.assertEqual([c for c in self.calls if c["kind"] == "freeze"], [])


# ---------------------------------------------------------------------------- pre (S0)
class Pre(Script):
    def setUp(self):
        super().setUp()
        for suffix in FAMILY_SUFFIX.values():
            shutil.copyfile(REPO / "eval" / "gpu" / "jobs" / f"gm737-cre-grid{suffix}.toml",
                            self.jobs / f"gm737-cre-grid{suffix}.toml")

    def s0_json(self):
        return json.loads((self.out / "s0.json").read_text())

    def test_c_r2_within_0_001_of_gm736_passes_and_the_committed_grid_tomls_are_checked(self):
        self.scen["gatemed"] = {"models": 0.9966}
        r = self.run_script("pre")
        self.assert_ok(r)
        s0 = self.s0_json()
        self.assertTrue(s0["pass"])
        self.assertEqual(s0["cr2"]["median"], 0.9966)
        self.assertIn("S0 pass", self.summary)
        self.assertEqual(sorted(c["job"] for c in self.calls if c["kind"] == "budget"),
                         ["gm737-cre-grid-g6.toml", "gm737-cre-grid-g6e.toml", "gm737-cre-grid.toml"])
        [ex] = self.recipe_calls("export", "models")
        self.assertEqual(ex["alpha"], "0.7")

    def test_c_r2_off_by_more_than_0_001_is_a_stop(self):
        self.scen["gatemed"] = {"models": 0.9945}
        r = self.run_script("pre")
        self.assertNotEqual(r.returncode, 0)
        self.assertFalse(self.s0_json()["pass"])
        self.assertIn("STOP S0", self.summary)
        self.assertEqual([c for c in self.calls if c["kind"] == "budget"], [])

    def test_c_r1_above_1e_4_is_a_stop(self):
        self.scen["cr1"] = 1.5e-4
        r = self.run_script("pre")
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("STOP S0", self.summary)

    def test_a_committed_grid_toml_unlike_the_generated_one_fails(self):
        p = self.jobs / "gm737-cre-grid-g6.toml"
        p.write_text(p.read_text().replace("max_minutes = ", "max_minutes = 1"))
        r = self.run_script("pre")
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("gm737-cre-grid-g6.toml differs from the committed one", self.summary)

    def test_a_refused_family_is_named_and_none_admitted_fails(self):
        self.scen["budget"] = {"gm737-cre-grid-g6e.toml": 3}
        self.assert_ok(self.run_script("pre"))
        self.assertIn("refused (do not launch): gm737-cre-grid-g6e.toml(rc=3)", self.summary)
        self.scen["budget"] = {f"gm737-cre-grid{s}.toml": 3 for s in FAMILY_SUFFIX.values()}
        r = self.run_script("pre")
        self.assertNotEqual(r.returncode, 0)


# ---------------------------------------------------------------------------- einops pin
class Einops(Script):
    def test_a_python_without_the_pinned_einops_stops(self):
        fake = self.root / "fake"
        (fake / "einops").mkdir(parents=True)
        (fake / "einops" / "__init__.py").write_text('__version__ = "0.0.1"\n')
        self.extra_env["PYTHONPATH"] = str(fake)
        self.s0()
        r = self.run_script("quant", "--run", str(self.root / "none"))
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("lacks the pinned einops", self.summary)
        self.assertEqual([c for c in self.calls if c["tool"] == "pyq"], [])

    def test_the_pin_is_read_from_requirements_txt(self):
        import re
        req = (REPO / "eval" / "training" / "gm730" / "requirements.txt").read_text()
        pin = re.search(r"^einops==(\S+)", req, re.M).group(1)
        fake = self.root / "fake"
        (fake / "einops").mkdir(parents=True)
        (fake / "einops" / "__init__.py").write_text(f'__version__ = "{pin}"\n')
        self.extra_env["PYTHONPATH"] = str(fake)
        self.s0(ok=False)
        r = self.run_script("freeze", "--run", str(self.root))
        self.assertNotIn("einops", self.summary)
        self.assertIn("no passing", self.summary)
        self.assertNotEqual(r.returncode, 0)


if __name__ == "__main__":
    unittest.main()
