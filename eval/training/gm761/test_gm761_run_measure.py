"""Tests of gm761/run_measure.sh's stage dispatch and its exit-code to verdict mapping
(docs/design/GM-761-round2.md sections 5-7; behaviours 25-31 of the slice list). The script is copied
into a throwaway repo tree and run with bash against stubs: PY is a shell script that answers by the
file it is asked to run (freeze.py, make_jobs.py, budget.py, register_arms.py, gm700_rust_pairs.py,
gm761_d6_diag.py), `cargo` and the g-mesh binary are stubs that log their arguments. Nothing runs a
model, a build or the network. The inline pair filter of the ce stage is extracted from the script and
run against a fake gm700_rust_pairs module.

Not pinned here: the first heredoc of `pre` (C-0n, C-Fn, C-L need torch and the real CRE snapshot;
trainer-side checks are in gm730/test_gm761_train.py) and gm737/run_measure.sh's own stages (its
CRE_ROUTE is pinned as source text only).

Run: python -m pytest eval/training/gm761/test_gm761_run_measure.py
"""

import json
import os
import re
import shutil
import stat
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]
SCRIPT = HERE / "run_measure.sh"
G737_SCRIPT = REPO / "eval" / "training" / "gm737" / "run_measure.sh"
CAND, SHUF = "gm761-cre2-int8sq-structured", "gm761-cre2-shuf-int8sq-structured"

FAKE_PY = r'''#!/usr/bin/env bash
# stub of the gm730 venv python: answers by the script it is asked to run
echo "PY $*" >> "$STUB_LOG"
arg_after() { local f="$1"; shift; while [ $# -gt 0 ]; do [ "$1" = "$f" ] && { echo "$2"; return; }; shift; done; }
case "$1" in
  -c)
    case "$2" in
      *make_jobs*) echo "g5 g6 g6e"; exit 0 ;;
      *rerank_eval*) echo "stub-ce-model"; exit 0 ;;
    esac
    exec "$REAL_PY" "$@" ;;
  -)
    if [ "$#" = 9 ]; then cp "$STUB_NAMES_JSON" "$6"; exit 0; fi       # pre: names, C-0n, C-Fn, C-L
    if [ "$#" = 6 ]; then exec "$REAL_PY" "$@"; fi                     # pre: merge into s0.json
    if [ "$#" = 7 ]; then                                              # ce: keep the new pairs only
      : > "$4/pairs.jsonl"
      i=0; while [ "$i" -lt "${STUB_NEW_PAIRS:-0}" ]; do echo "{}" >> "$4/pairs.jsonl"; i=$((i+1)); done
      echo '{"pairs": 5, "new": '"${STUB_NEW_PAIRS:-0}"'}'
      exit 0
    fi
    exit 97 ;;
esac
case "$(basename "$1")" in
  freeze.py) echo "cre2: winner stub-config dev MRR 0.5600; S1 stub"; exit "${STUB_FREEZE_RC:-0}" ;;
  make_jobs.py)
    out="$(arg_after --out-dir "$@")"; fam="$(arg_after --family "$@")"
    mkdir -p "$out"; suffix=""; [ "$fam" = g5 ] || suffix="-$fam"
    echo "name = \"stub\"" > "$out/gm761-cre2-final$suffix.toml"; exit 0 ;;
  budget.py)
    job="$(arg_after --job "$@")"
    case " ${STUB_BUDGET_REFUSE:-} " in *" $(basename "$job") "*) echo "REFUSED"; exit 3 ;; esac
    echo "ok"; exit 0 ;;
  register_arms.py)
    if [ "$2" = embed ]; then echo "name = \"$(arg_after --name "$@")\"" >> "$STUB_VARIANTS"; fi
    exit 0 ;;
  gm700_rust_pairs.py)
    if [ "$2" = dump ]; then d="$(arg_after --out "$@")"; mkdir -p "$d"; echo '[]' > "$d/keys.json"; : > "$d/pairs.jsonl"; fi
    exit 0 ;;
  gm761_d6_diag.py) exit "${STUB_DIAG_RC:-0}" ;;
esac
echo "unexpected stub call: $*" >&2
exit 98
'''

CARGO = r'''#!/usr/bin/env bash
echo "CARGO $*" >> "$STUB_LOG"
case "$*" in
  *dump_logits_for_the_offline_eval*) echo "test result: ok. ${STUB_PASSED:-1} passed; 0 failed" ;;
esac
exit 0
'''

BIN = r'''#!/usr/bin/env bash
echo "BIN $*" >> "$STUB_LOG"
exit 0
'''

GM737 = r'''#!/usr/bin/env bash
echo "GM737 route=${CRE_ROUTE:-unset} out=${GM737_OUT:-unset} args=$*" >> "$STUB_LOG"
echo "${EVAL_DATA:-unset}" > "$STUB_LOG.evaldata"
if [ "$1" = pre ] && [ -n "${STUB_S0:-}" ]; then mkdir -p "$GM737_OUT"; cp "$STUB_S0" "$GM737_OUT/s0.json"; fi
exit "${STUB_GM737_RC:-0}"
'''


def write_exec(path, text):
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text)
    path.chmod(path.stat().st_mode | stat.S_IEXEC)
    return path


class Harness(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name).resolve()
        self.repo = self.root / "repo"
        shutil.copyfile(SCRIPT, self.repo_file("eval/training/gm761/run_measure.sh"))
        write_exec(self.repo / "eval/training/gm737/run_measure.sh", GM737)
        (self.repo / "eval/training/gm730").mkdir(parents=True)
        (self.repo / "eval/embedding/v2").mkdir(parents=True)
        self.variants = self.repo / "eval/embedding/v2/variants.toml"
        self.variants.write_text("")
        self.jobs = self.repo / "eval/gpu/jobs"
        self.jobs.mkdir(parents=True)
        self.bin = self.root / "bin"
        write_exec(self.bin / "fakepy", FAKE_PY)
        write_exec(self.bin / "cargo", CARGO)
        write_exec(self.bin / "g-mesh", BIN)
        self.log = self.root / "stub.log"
        self.log.write_text("")
        self.out = self.root / "out"
        self.eval_data = self.root / "evaldata"
        self.work = self.eval_data / "work"
        self.work.mkdir(parents=True)
        self.env = {**os.environ, "PATH": f"{self.bin}:{os.environ['PATH']}", "PY": str(self.bin / "fakepy"),
                    "REAL_PY": sys.executable, "STUB_LOG": str(self.log), "STUB_VARIANTS": str(self.variants),
                    "GMESH_DATA": str(self.root / "data"), "GM761_OUT": str(self.out), "EVAL_DATA": str(self.eval_data),
                    "GMESH_BIN": str(self.bin / "g-mesh"), "GM761_CAFFEINATED": "1", "THREADS": "1"}
        for k in [k for k in self.env if k.startswith(("GM761_NAMES", "GM737_FINAL", "GM730_DATA", "GM456_DATA", "GM761_DATA",
                                                       "QAT_STEPS", "CRE_ROUTE"))]:
            del self.env[k]

    def repo_file(self, rel):
        p = self.repo / rel
        p.parent.mkdir(parents=True, exist_ok=True)
        return p

    def sh(self, *args, **env):
        e = {**self.env, **{k: str(v) for k, v in env.items()}}
        p = subprocess.run(["bash", str(self.repo / "eval/training/gm761/run_measure.sh"), *map(str, args)], env=e,
                           capture_output=True, text=True, timeout=120)
        return p

    def summary(self):
        f = self.out / "summary.txt"
        return f.read_text() if f.exists() else ""

    def calls(self, kind=None):
        lines = self.log.read_text().splitlines()
        return [l for l in lines if kind is None or l.startswith(kind + " ")]

    def s0(self, **over):
        s0 = {"pass": True, "c0": {"mrr": 0.45697}, "c0n": {"nameMrr": 0.2}}
        s0.update(over)
        self.out.mkdir(parents=True, exist_ok=True)
        (self.out / "s0.json").write_text(json.dumps(s0))


# ---------------------------------------------------------------------------- usage (behaviour 25)
class Usage(Harness):
    def test_an_unknown_command_or_no_command_exits_2_with_the_usage_line(self):
        for args in (("bogus",), ()):
            p = self.sh(*args)
            self.assertEqual(p.returncode, 2, args)
            self.assertIn("usage: run_measure.sh", p.stderr)
        self.assertEqual(self.calls("PY"), [p for p in self.calls("PY") if "make_jobs" in p])

    def test_an_unknown_argument_exits_2(self):
        p = self.sh("gate", "--nonsense")
        self.assertEqual(p.returncode, 2)
        self.assertIn("unknown argument --nonsense", p.stderr)

    def test_freeze_quant_and_runs_need_a_run_dir(self):
        for cmd in ("freeze", "quant", "runs"):
            p = self.sh(cmd)
            self.assertEqual(p.returncode, 2, cmd)
            self.assertIn(f"{cmd} needs --run", p.stderr)
        self.assertFalse((self.out / "summary.txt").exists())

    def test_the_other_stages_do_not_need_a_run_dir(self):
        self.assertNotEqual(self.sh("gate").returncode, 2)  # fails later, on the missing caches


# ---------------------------------------------------------------------------- pre (behaviour 26)
def s0_files(root, **kw):
    """(gm737's s0.json, the names/C-L json the first heredoc writes): a passing pair, with overrides."""
    s0 = {"pass": True, "c0": {"mrr": 0.45697}}
    names = {"names": {"dir": "d", "manifestSha256": "m", "train": 10, "dev": 5, "predicateSha256": "p",
                       "predicateNow": "p", "pass": True},
             "c0n": {"nameMrr": 0.20, "nameTop1": 0.1, "mrr": 0.45},
             "cfn": {"nameMrr": 0.15, "nameTop1": 0.05, "mrr": 0.56, "belowC0n": True},
             "cl": {"pairs": 60, "kinds": ["Wqkv", "fc11", "fc12", "fc2", "out_proj"], "mergedMaxCosDist": 5e-7,
                    "texts": 100, "loraBNonZero": 60, "loraB": 60, "loraANonZero": 0, "loss": 1.0, "pass": True}}
    for k, v in kw.items():
        top, _, sub = k.partition("__")
        (names if top in names else s0)[top] = v if not sub else {**(names if top in names else s0)[top], sub: v}
    a, b = Path(root) / "stub-s0.json", Path(root) / "stub-names.json"
    a.write_text(json.dumps(s0))
    b.write_text(json.dumps(names))
    return a, b


class Pre(Harness):
    def run_pre(self, **kw):
        a, b = s0_files(self.root, **kw)
        final = self.root / "gm737-final"
        final.mkdir(exist_ok=True)
        return self.sh("pre", STUB_S0=a, STUB_NAMES_JSON=b, GM737_FINAL=final)

    def s0_json(self):
        return json.loads((self.out / "s0.json").read_text())

    def test_pre_runs_gm737_pre_on_route_cre2_and_passes_when_every_check_passes(self):
        p = self.run_pre()
        self.assertEqual(p.returncode, 0, p.stderr)
        self.assertEqual(self.calls("GM737"), [f"GM737 route=cre2 out={self.out} args=pre"])
        s0 = self.s0_json()
        self.assertTrue(s0["pass"] and s0["gm737Pass"] and s0["c0Check"]["pass"] and s0["cl"]["mergedPass"])
        self.assertEqual((s0["c0Check"]["want"], s0["c0Check"]["tol"]), (0.45697, 0.001))
        self.assertEqual(s0["cl"]["mergedTol"], 1e-6)
        self.assertIn("S0 pass; --base-mrr 0.45697 --base-name-mrr 0.2", self.summary())

    def test_a_failing_check_stops_s0_with_a_non_zero_exit(self):
        cases = {
            "gm737": {"pass": False},
            "c0 off by more than the tolerance": {"c0": {"mrr": 0.45798}},
            "names check": {"names__pass": False},
            "C-L pair/kind check": {"cl__pass": False},
            "merged cosine distance above 1e-6": {"cl__mergedMaxCosDist": 1.1e-6},
        }
        for what, kw in cases.items():
            with self.subTest(what):
                shutil.rmtree(self.out, ignore_errors=True)
                p = self.run_pre(**kw)
                self.assertNotEqual(p.returncode, 0, what)
                self.assertFalse(self.s0_json()["pass"], what)
                self.assertIn("STOP S0", self.summary())
                self.assertNotIn("S0 pass;", self.summary())

    def test_the_c0_and_merged_tolerances_are_inclusive_at_the_edge(self):
        p = self.run_pre(c0={"mrr": 0.45697 + 0.001}, cl__mergedMaxCosDist=1e-6)
        self.assertEqual(p.returncode, 0, p.stderr)
        self.assertTrue(self.s0_json()["pass"])

    def test_c_fn_not_below_c_0n_is_recorded_and_does_not_stop_s0(self):
        p = self.run_pre(cfn={"nameMrr": 0.30, "nameTop1": 0.1, "mrr": 0.56, "belowC0n": False})
        self.assertEqual(p.returncode, 0, p.stderr)
        self.assertFalse(self.s0_json()["cfn"]["belowC0n"])
        self.assertIn("C-Fn < C-0n: False", self.summary())

    def test_a_failing_gm737_pre_ends_the_stage_before_the_names_checks(self):
        a, b = s0_files(self.root)
        p = self.sh("pre", STUB_S0=a, STUB_NAMES_JSON=b, GM737_FINAL=self.root, STUB_GM737_RC=1)
        self.assertNotEqual(p.returncode, 0)
        self.assertIn("FAILED at stage", self.summary())
        self.assertEqual([l for l in self.calls("PY") if l.startswith("PY - ")], [])


# ---------------------------------------------------------------------------- freeze (behaviour 27)
class Freeze(Harness):
    RUN = "pulled-grid"

    def installed(self):
        return sorted(p.name for p in self.jobs.glob("*.toml"))

    def test_freeze_needs_a_passing_s0(self):
        p = self.sh("freeze", "--run", self.RUN)
        self.assertNotEqual(p.returncode, 0)
        self.assertIn("no passing", self.summary())
        self.s0(**{"pass": False})
        self.assertNotEqual(self.sh("freeze", "--run", self.RUN).returncode, 0)
        self.assertEqual([l for l in self.calls("PY") if re.search(r"freeze.py|budget.py|make_jobs.py final", l)], [])

    def test_freeze_passes_c0_and_c0n_from_s0_json_to_freeze_py(self):
        self.s0(c0={"mrr": 0.45697}, c0n={"nameMrr": 0.2345})
        p = self.sh("freeze", "--run", self.RUN)
        self.assertEqual(p.returncode, 0, p.stderr)
        [call] = [l for l in self.calls("PY") if "freeze.py" in l]
        self.assertIn(f"--route cre2 --run {self.RUN}", call)
        self.assertIn("--base-mrr 0.45697 --base-name-mrr 0.2345", call)
        self.assertIn(str(self.root / "data" / "gm761" / "final_configs.json"), call)

    def test_exit_2_from_freeze_ends_the_stage_with_a_stop_summary_exit_0_and_no_final_toml(self):
        self.s0()
        (self.jobs / "gm761-cre2-final.toml").write_text("older")
        p = self.sh("freeze", "--run", self.RUN, STUB_FREEZE_RC=2)
        self.assertEqual(p.returncode, 0, p.stderr)
        self.assertIn("freeze cre2: STOP", self.summary())
        self.assertEqual([l for l in self.calls("PY") if "make_jobs" in l and "final" in l], [])
        self.assertFalse((self.out / "final-staged").exists())
        self.assertEqual(self.installed(), ["gm761-cre2-final.toml"])  # nothing new, nothing removed

    def test_any_other_freeze_failure_fails_the_stage(self):
        self.s0()
        p = self.sh("freeze", "--run", self.RUN, STUB_FREEZE_RC=1)
        self.assertNotEqual(p.returncode, 0)
        self.assertIn("FAILED at stage freeze", self.summary())
        self.assertEqual(self.installed(), [])

    def test_a_pass_stages_a_final_toml_per_family_and_installs_each_budget_admitted_one(self):
        self.s0()
        p = self.sh("freeze", "--run", self.RUN)
        self.assertEqual(p.returncode, 0, p.stderr)
        mj = [l for l in self.calls("PY") if "make_jobs.py final" in l]
        self.assertEqual([re.search(r"--family (\S+)", l).group(1) for l in mj], ["g5", "g6", "g6e"])
        self.assertTrue(all("--route cre2" in l for l in mj))
        self.assertEqual(self.installed(), ["gm761-cre2-final-g6.toml", "gm761-cre2-final-g6e.toml", "gm761-cre2-final.toml"])
        self.assertEqual(len([l for l in self.calls("PY") if "budget.py check --job" in l]), 3)
        self.assertEqual(len([l for l in self.calls("PY") if "freeze.py" in l]), 1)

    def test_a_budget_refused_toml_is_not_installed_and_an_older_copy_is_removed(self):
        self.s0()
        (self.jobs / "gm761-cre2-final-g6.toml").write_text("older")
        p = self.sh("freeze", "--run", self.RUN, STUB_BUDGET_REFUSE="gm761-cre2-final-g6.toml")
        self.assertEqual(p.returncode, 0, p.stderr)
        self.assertEqual(self.installed(), ["gm761-cre2-final-g6e.toml", "gm761-cre2-final.toml"])
        self.assertIn("refused (not installed, do not launch): gm761-cre2-final-g6.toml(rc=3)", self.summary())

    def test_when_every_toml_is_refused_none_is_installed_and_the_stage_fails(self):
        self.s0()
        p = self.sh("freeze", "--run", self.RUN, STUB_BUDGET_REFUSE="gm761-cre2-final.toml gm761-cre2-final-g6.toml "
                                                                   "gm761-cre2-final-g6e.toml")
        self.assertNotEqual(p.returncode, 0)
        self.assertEqual(self.installed(), [])
        self.assertIn("REFUSED", self.summary())


# ---------------------------------------------------------------------------- quant (behaviour 28)
class Quant(Harness):
    def test_quant_refuses_without_a_passing_s0_and_never_calls_gm737(self):
        p = self.sh("quant", "--run", "r")
        self.assertNotEqual(p.returncode, 0)
        self.assertIn("no passing", self.summary())
        self.s0(**{"pass": False})
        self.assertNotEqual(self.sh("quant", "--run", "r").returncode, 0)
        self.assertEqual(self.calls("GM737"), [])

    def test_quant_forwards_run_qat_run_and_qat_steps_to_gm737_quant_on_route_cre2(self):
        self.s0()
        p = self.sh("quant", "--run", "R", "--qat-run", "Q", "--qat-steps", "5")
        self.assertEqual(p.returncode, 0, p.stderr)
        self.assertEqual(self.calls("GM737"), [f"GM737 route=cre2 out={self.out} args=quant --run R --qat-run Q --qat-steps 5"])

    def test_quant_forwards_only_what_it_was_given(self):
        self.s0()
        self.assertEqual(self.sh("quant", "--run", "R").returncode, 0)
        self.assertEqual(self.calls("GM737"), [f"GM737 route=cre2 out={self.out} args=quant --run R"])
        self.assertEqual(self.sh("quant", "--run", "R", QAT_STEPS="9").returncode, 0)
        self.assertEqual(self.calls("GM737")[-1].split("args=")[1], "quant --run R --qat-steps 9")


    def test_gm737_sees_the_eval_data_this_script_resolved_from_gmesh_eval_data(self):
        self.s0()
        env = {k: v for k, v in self.env.items() if k != "EVAL_DATA"}
        env["GMESH_EVAL_DATA"] = str(self.root / "ged")
        p = subprocess.run(["bash", str(self.repo / "eval/training/gm761/run_measure.sh"), "quant", "--run", "R"],
                           env=env, capture_output=True, text=True, timeout=120)
        self.assertEqual(p.returncode, 0, p.stderr)
        self.assertEqual((self.root / "stub.log.evaldata").read_text().strip(), str(self.root / "ged" / "v2"))

# ---------------------------------------------------------------------------- runs (behaviour 29)
class Runs(Harness):
    CORPORA = "excalidraw g-mesh gin py-requests ripgrep task-tracker-mcp".split()

    def recipe(self):
        q = self.out / "quant"
        q.mkdir(parents=True, exist_ok=True)
        (q / "recipe.json").write_text(json.dumps({"modelDir": "/models/cand-int8"}))

    def test_runs_refuses_without_the_binary_or_the_recipe(self):
        p = self.sh("runs", "--run", "r", GMESH_BIN=self.root / "no-binary")
        self.assertNotEqual(p.returncode, 0)
        self.assertIn("no g-mesh binary", self.summary())
        p = self.sh("runs", "--run", "r")
        self.assertNotEqual(p.returncode, 0)
        self.assertIn("recipe.json", self.summary())
        self.assertEqual(self.calls("BIN"), [])

    def test_the_candidate_and_shuffled_arms_are_registered_with_their_roles_and_sources(self):
        self.recipe()
        p = self.sh("runs", "--run", "r")
        self.assertEqual(p.returncode, 0, p.stderr)
        reg = [l for l in self.calls("PY") if "register_arms.py embed" in l]
        self.assertEqual(len(reg), 2)
        self.assertTrue(reg[0].endswith(f"embed --name {CAND} --base cre --src /models/cand-int8 --role quality"), reg[0])
        self.assertTrue(reg[1].endswith(f"embed --name {SHUF} --base cre --src {self.out}/quant/shuffled/coderankembed-int8-sq-s7 "
                                        "--role informational"), reg[1])
        self.assertTrue(any(f"register_arms.py verify --names {CAND},{SHUF}" in l for l in self.calls("PY")))
        self.assertTrue(any(f"register_arms.py check-run" in l and f"--names {CAND},{SHUF}" in l for l in self.calls("PY")))

    def test_an_arm_variants_toml_already_names_is_not_registered_again(self):
        self.recipe()
        self.variants.write_text(f'[[variant]]\nname = "{CAND}"\n')
        self.assertEqual(self.sh("runs", "--run", "r").returncode, 0)
        reg = [l for l in self.calls("PY") if "register_arms.py embed" in l]
        self.assertEqual(len(reg), 1)
        self.assertIn(f"--name {SHUF}", reg[0])
        self.log.write_text("")
        self.variants.write_text(f'name = "{CAND}"\nname = "{SHUF}"\n')
        self.assertEqual(self.sh("runs", "--run", "r").returncode, 0)
        self.assertEqual([l for l in self.calls("PY") if "register_arms.py embed" in l], [])
        self.assertTrue(any("register_arms.py verify" in l for l in self.calls("PY")))  # still verified

    def test_the_runs_stage_runs_only_debug_embed_eval_run_on_the_six_corpora_and_no_report(self):
        self.recipe()
        self.assertEqual(self.sh("runs", "--run", "r").returncode, 0)
        bins = self.calls("BIN")
        self.assertEqual(len(bins), 12)
        seen = []
        for l in bins:
            self.assertTrue(l.startswith("BIN debug-embed-eval run --eval-dir "), l)
            self.assertNotIn("report", l)
            seen.append((re.search(r"--variant (\S+)", l).group(1), re.search(r"--corpus (\S+)", l).group(1)))
        self.assertEqual(seen, [(arm, c) for arm in (CAND, SHUF) for c in self.CORPORA])
        self.assertNotIn("report", " ".join(self.calls()))


# ---------------------------------------------------------------------------- ce (behaviour 30)
def pair_filter():
    """The python of the ce stage that keeps only the pairs the cache's Rust arm lacks."""
    text = SCRIPT.read_text()
    m = re.search(r"<<'PYEOF'\n(import argparse, json, sys.*?)\nPYEOF", text, re.S)
    assert m, "the pair filter heredoc is gone from run_measure.sh"
    return m.group(1)


@unittest.skipUnless(sys.platform == "darwin", "the ce stage clones caches with `cp -c` (APFS)")
class Ce(Harness):
    CACHES = {("l6", "rerank_cache_gm761r2_l6", "rerank_cache_gm761"),
              ("qat", "rerank_cache_gm761r2_qat", "rerank_cache_gm741_qat"),
              ("l6", "rerank_cache_gm761r2_shuf_l6", "rerank_cache_gm761")}

    def setUp(self):
        super().setUp()
        for arm in (CAND, SHUF):
            d = self.work / "runs" / arm / "gin"
            d.mkdir(parents=True)
            (d / "manifest.json").write_text("{}")
        for base in ("rerank_cache_gm761", "rerank_cache_gm741_qat"):
            (self.work / base).mkdir()
            (self.work / base / "base.marker").write_text(base)

    def test_a_missing_v2_run_stops_the_stage_before_any_build(self):
        shutil.rmtree(self.work / "runs" / SHUF)
        p = self.sh("ce")
        self.assertNotEqual(p.returncode, 0)
        self.assertIn(f"no v2 run of {SHUF}", self.summary())
        self.assertEqual(self.calls("CARGO"), [])

    def test_a_missing_target_cache_is_an_apfs_clone_of_its_base_cache(self):
        p = self.sh("ce", STUB_NEW_PAIRS=0)
        self.assertEqual(p.returncode, 0, p.stderr)
        for _, target, base in self.CACHES:
            self.assertEqual((self.work / target / "base.marker").read_text(), base, target)
        self.assertIn("CE DONE", self.summary())

    def test_an_existing_target_cache_is_kept_and_nothing_is_cloned_into_it(self):
        mine = self.work / "rerank_cache_gm761r2_l6"
        mine.mkdir()
        (mine / "mine.marker").write_text("mine")
        self.assertEqual(self.sh("ce", STUB_NEW_PAIRS=0).returncode, 0)
        self.assertEqual(sorted(x.name for x in mine.iterdir()), ["mine.marker"])
        self.assertTrue((self.work / "rerank_cache_gm761r2_qat" / "base.marker").exists())  # the others were cloned

    def test_no_new_pairs_means_no_rust_run_and_no_import(self):
        self.assertEqual(self.sh("ce", STUB_NEW_PAIRS=0).returncode, 0)
        self.assertEqual([l for l in self.calls("CARGO") if "dump_logits" in l], [])
        self.assertEqual([l for l in self.calls("PY") if "gm700_rust_pairs.py import" in l], [])
        self.assertEqual(len([l for l in self.calls("PY") if "gm700_rust_pairs.py dump" in l]), 3)
        self.assertIn("rust none needed", self.summary())

    def test_new_pairs_run_the_dump_test_once_per_arm_and_import_its_scores(self):
        self.assertEqual(self.sh("ce", STUB_NEW_PAIRS=2).returncode, 0)
        self.assertEqual(len([l for l in self.calls("CARGO") if "dump_logits" in l]), 3)
        imp = [l for l in self.calls("PY") if "gm700_rust_pairs.py import" in l]
        self.assertEqual(len(imp), 3)
        self.assertEqual(sorted(re.search(r"--st-runs (\S+)", l).group(1) for l in imp),
                         sorted([f"runs/{CAND}", f"runs/{CAND}", f"runs/{SHUF}"]))

    def test_a_dump_test_that_did_not_run_exactly_once_fails_the_stage(self):
        for passed in (0, 2):
            with self.subTest(passed=passed):
                shutil.rmtree(self.out, ignore_errors=True)
                self.log.write_text("")
                p = self.sh("ce", STUB_NEW_PAIRS=1, STUB_PASSED=passed)
                self.assertNotEqual(p.returncode, 0)
                self.assertIn("the dump test did not run once", self.summary())
                self.assertEqual([l for l in self.calls("PY") if "gm700_rust_pairs.py import" in l], [])

    def test_the_pair_filter_keeps_only_pairs_the_rust_arm_has_not_scored(self):
        mod = self.root / "fake"
        mod.mkdir()
        (mod / "gm700_rust_pairs.py").write_text(
            "import json\n"
            "class _Cache:\n"
            "    def __init__(self, d): self.d = d\n"
            "class B:\n"
            "    @staticmethod\n"
            "    def file_shas(work, arm): return {}\n"
            "    @staticmethod\n"
            "    def open_cache(cache, cs, work, rust_arm, shas):\n"
            "        return _Cache(json.loads((cache / 'scored.json').read_text()))\n"
            "def setup(a): return ('cs', None)\n"
            "def arms(a): return ('py', 'rust')\n")
        cache = self.root / "cache"
        cache.mkdir()
        (cache / "scored.json").write_text(json.dumps({"ce": {"q1": {"h1": 0.5, "h2": None}, "q2": {"h1": -1.0}}}))
        d = self.root / "dump"
        d.mkdir()
        keys = [["ce", "q1", "h1"], ["ce", "q1", "h2"], ["ce", "q2", "h1"], ["ce", "q3", "h9"]]
        (d / "keys.json").write_text(json.dumps(keys))
        (d / "pairs.jsonl").write_text("".join(json.dumps({"i": i}) + "\n" for i in range(4)))
        p = subprocess.run([sys.executable, "-", str(mod), str(self.work), str(d), str(cache), "ce", "runs/x"],
                           input=pair_filter(), capture_output=True, text=True)
        self.assertEqual(p.returncode, 0, p.stderr)
        self.assertEqual(json.loads(p.stdout), {"pairs": 4, "new": 2})
        self.assertEqual(json.loads((d / "keys.json").read_text()), [keys[1], keys[3]])  # unscored and unknown
        self.assertEqual([json.loads(l)["i"] for l in (d / "pairs.jsonl").read_text().splitlines()], [1, 3])
        self.assertEqual(len((d / "pairs.all.jsonl").read_text().splitlines()), 4)


# ---------------------------------------------------------------------------- gate (behaviour 31)
class Gate(Harness):
    ARMS = "J40,J20,F,Fq,B,Fm,N,Nq,S"

    def caches(self):
        for c in ("rerank_cache_gm761r2_l6", "rerank_cache_gm761r2_qat", "rerank_cache_gm761r2_shuf_l6"):
            (self.work / c).mkdir(exist_ok=True)

    def gate(self, rc):
        self.caches()
        return self.sh("gate", STUB_DIAG_RC=rc)

    def test_exit_codes_0_3_1_give_a_verdict_and_the_stage_exits_0(self):
        verdicts = {0: "all FIT gates pass: TEST run", 3: "only go cells fail: D-G", 1: "a FIT gate fails: report, owner question"}
        for rc, text in verdicts.items():
            with self.subTest(rc=rc):
                shutil.rmtree(self.out, ignore_errors=True)
                p = self.gate(rc)
                self.assertEqual(p.returncode, 0, p.stderr)
                self.assertIn(f"gate (exit {rc}): {text}", self.summary())
                self.assertNotIn("FAILED", self.summary())

    def test_exit_2_a_control_stop_exits_the_stage_with_2_and_no_verdict(self):
        p = self.gate(2)
        self.assertEqual(p.returncode, 2)
        self.assertIn("gate (exit 2): a control stopped the run: no verdict", self.summary())

    def test_any_other_exit_code_fails_the_stage_naming_it(self):
        for rc in (4, 137):
            with self.subTest(rc=rc):
                shutil.rmtree(self.out, ignore_errors=True)
                p = self.gate(rc)
                self.assertNotIn(p.returncode, (0, 2))
                self.assertIn(f"gm761_d6_diag.py exit {rc}", self.summary())
                self.assertIn("FAILED at stage gate", self.summary())

    def test_the_diag_runs_all_nine_arms_on_the_candidate_and_shuffled_runs(self):
        self.assertEqual(self.gate(0).returncode, 0)
        [call] = [l for l in self.calls("PY") if "gm761_d6_diag.py" in l]
        self.assertIn(f"--work {self.work} --out-dir {self.out}/gate --arms {self.ARMS} ", call)
        self.assertTrue(call.endswith(f"--cand-run runs/{CAND} --shuf-run runs/{SHUF}"), call)

    def test_a_missing_ce_cache_stops_the_stage_before_the_diag(self):
        self.caches()
        shutil.rmtree(self.work / "rerank_cache_gm761r2_qat")
        p = self.sh("gate")
        self.assertNotEqual(p.returncode, 0)
        self.assertIn("rerank_cache_gm761r2_qat (run the ce stage)", self.summary())
        self.assertEqual([l for l in self.calls("PY") if "gm761_d6_diag.py" in l], [])


# ---------------------------------------------------------------------------- gm737 CRE_ROUTE (behaviour 24)
class Gm737CreRoute(unittest.TestCase):
    """Source pin only: gm737's pre and quant stages need the whole GM-737 toolchain."""

    def test_cre_route_defaults_to_cre_and_picks_the_route_of_the_grid_and_qat_tomls(self):
        text = G737_SCRIPT.read_text()
        self.assertIn('CRE_ROUTE="${CRE_ROUTE:-cre}"', text)
        lines = [l for l in text.splitlines() if "make_jobs.py" in l and not l.lstrip().startswith("#")]
        routed = [l for l in lines if '--route "$CRE_ROUTE"' in l]
        self.assertEqual(sorted(re.search(r"make_jobs.py\" (\w+)", l).group(1) for l in routed), ["grid", "qat"])


if __name__ == "__main__":
    unittest.main()
