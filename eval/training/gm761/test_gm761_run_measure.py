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
  repro_dev.py) echo "stub repro_dev $*"; exit "${STUB_REPRO_RC:-0}" ;;
  soup.py)
    out="$(arg_after --out "$@")"
    case "$2" in
      dev) cp "$STUB_SOUP_DEV" "$out"; exit 0 ;;
      select) cp "$STUB_SOUP_SELECT" "$out"; exit "${STUB_SELECT_RC:-0}" ;;
      mix) for st in final shuffled; do mkdir -p "$out/out/$st"; cp "$STUB_SOUP_EXPORT" "$out/out/$st/export.json"; done; exit 0 ;;
      cm) cp "$STUB_SOUP_CM" "$out"; exit 0 ;;
    esac ;;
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
echo "${GM737_NO_QAT-unset}" > "$STUB_LOG.noqat"
if [ "$1" = quant ] && [ -n "${STUB_RECIPE:-}" ]; then mkdir -p "$GM737_OUT/quant"; echo '{}' > "$GM737_OUT/quant/recipe.json"; fi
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


# ---------------------------------------------------------------------------- round 3 (ROUND=r3)
CAND3, SHUF3 = "gm761-cre3-int8sq-structured", "gm761-cre3-shuf-int8sq-structured"
R3_CACHES = ("rerank_cache_gm761r3_l6", "rerank_cache_gm761r3_qat", "rerank_cache_gm761r3_shuf_l6")


class R3Harness(Harness):
    """ROUND=r3 with GM761_DATA under the temp dir: r3's OUT is <data>/measure-r3, round 2's <data>/measure; the
    inherited GM761_OUT points at a decoy that r3 must ignore."""

    def setUp(self):
        super().setUp()
        self.data = self.root / "g761"
        self.r2 = self.data / "measure"
        self.r3 = self.data / "measure-r3"
        self.decoy = self.root / "decoy-out"
        self.out = self.r3
        self.env.update(ROUND="r3", GM761_DATA=str(self.data), GM761_OUT=str(self.decoy),
                        GMESH_DATA=str(self.root / "gm"))
        self.env.pop("GM761_R3_OUT", None)
        self.env.pop("GM761_R2_OUT", None)

    def r2_s0(self, **over):
        s0 = {"pass": True, "cfn": {"mrr": 0.561, "nameMrr": 0.15}}
        s0.update(over)
        self.r2.mkdir(parents=True, exist_ok=True)
        (self.r2 / "s0.json").write_text(json.dumps(s0))
        return s0


class R3Out(R3Harness):
    def test_r3_ignores_gm761_out_and_writes_under_measure_r3_in_the_data_dir(self):
        p = self.sh("gate")
        self.assertNotEqual(p.returncode, 0)  # no caches yet; the point is where the summary lands
        self.assertIn("gate: no", self.summary())
        self.assertTrue((self.r3 / "summary.txt").exists())
        self.assertFalse(self.decoy.exists())

    def test_gm761_r3_out_chooses_the_r3_dir(self):
        alt = self.root / "alt3"
        p = self.sh("gate", GM761_R3_OUT=alt)
        self.assertNotEqual(p.returncode, 0)
        self.assertTrue((alt / "summary.txt").exists())
        self.assertFalse(self.r3.exists() or self.decoy.exists())

    def test_r3_refuses_round_2s_dir_by_default_path_by_env_and_by_resolved_path(self):
        link = self.root / "link-to-r2"
        self.r2.mkdir(parents=True)
        link.symlink_to(self.r2)
        cases = {"literal": {"GM761_R3_OUT": self.r2},
                 "round-2 dir set by GM761_R2_OUT": {"GM761_R2_OUT": self.r3 / "..", "GM761_R3_OUT": self.r3 / ".." },
                 "symlink": {"GM761_R3_OUT": link}}
        for what, env in cases.items():
            with self.subTest(what):
                before = sorted(self.r2.iterdir())
                p = self.sh("gate", **env)
                self.assertEqual(p.returncode, 2, p.stderr)
                self.assertIn("is round 2's dir; set GM761_R3_OUT to another dir", p.stderr)
                self.assertEqual(sorted(self.r2.iterdir()), before, "nothing is written into round 2's dir")
                self.assertEqual(self.calls("PY"), [l for l in self.calls("PY") if "make_jobs" in l])

    def test_the_guard_compares_with_gm761_r2_out_when_it_is_set(self):
        r2 = self.root / "elsewhere-r2"
        r2.mkdir()
        p = self.sh("gate", GM761_R2_OUT=r2, GM761_R3_OUT=r2)
        self.assertEqual(p.returncode, 2)
        self.assertIn("is round 2's dir", p.stderr)
        p = self.sh("gate", GM761_R2_OUT=r2)  # r3 default dir differs from this r2: allowed
        self.assertNotEqual(p.returncode, 2)

    def test_round_2_still_honours_gm761_out_even_when_it_is_the_default_data_dir(self):
        p = self.sh("gate", ROUND="r2", GM761_OUT=self.r2)
        self.assertNotEqual(p.returncode, 2, p.stderr)
        self.assertTrue((self.r2 / "summary.txt").exists())


class R3Usage(R3Harness):
    def test_round_must_be_r2_or_r3(self):
        p = self.sh("gate", ROUND="r4")
        self.assertEqual(p.returncode, 2)
        self.assertIn("ROUND must be r2 or r3, not r4", p.stderr)

    def test_r3_runs_only_soup_quant_runs_ce_gate(self):
        for cmd in ("pre", "freeze", "bogus", ""):
            with self.subTest(cmd):
                p = self.sh(*([cmd] if cmd else []))
                self.assertEqual(p.returncode, 2)
                self.assertIn("usage: ROUND=r3 run_measure.sh soup | quant", p.stderr)
        self.assertFalse(self.r3.exists())

    def test_round_2_has_no_soup_command_and_keeps_its_own_usage_line(self):
        for rd in ("r2", None):
            with self.subTest(rd):
                p = self.sh("soup", ROUND=rd or "", GM761_OUT=self.out)
                self.assertEqual(p.returncode, 2)
                self.assertIn("usage: run_measure.sh pre | freeze", p.stderr)
                self.assertNotIn("ROUND=r3 run_measure", p.stderr)


class R3Gate(R3Harness):
    def caches(self, names=R3_CACHES):
        for c in names:
            (self.work / c).mkdir(exist_ok=True)

    def diag_call(self, **env):
        self.caches()
        p = self.sh("gate", STUB_DIAG_RC=0, **env)
        self.assertEqual(p.returncode, 0, p.stderr + self.summary())
        [call] = [l for l in self.calls("PY") if "gm761_d6_diag.py" in l]
        return call

    def test_r3_gate_uses_the_r3_runs_caches_margin_and_cm_json(self):
        call = self.diag_call()
        self.assertIn(f"--work {self.work} --out-dir {self.r3}/gate --arms {Gate.ARMS} ", call)
        self.assertIn(f"--cand-run runs/{CAND3} --shuf-run runs/{SHUF3}", call)
        self.assertIn(f"--cand-l6-cache-dir {self.work}/rerank_cache_gm761r3_l6", call)
        self.assertIn(f"--cand-qat-cache-dir {self.work}/rerank_cache_gm761r3_qat", call)
        self.assertIn(f"--shuf-l6-cache-dir {self.work}/rerank_cache_gm761r3_shuf_l6", call)
        self.assertIn("--misled-margin 1.5", call)
        self.assertTrue(call.endswith(f"--cm-json {self.r3}/cm.json"), call)
        self.assertNotIn("gm761r2", call)

    def test_misled_margin_is_overridable_from_the_environment(self):
        self.assertIn("--misled-margin 2.5", self.diag_call(MISLED_MARGIN="2.5"))

    def test_r3_gate_needs_the_r3_caches_not_round_2s(self):
        self.caches(("rerank_cache_gm761r2_l6", "rerank_cache_gm761r2_qat", "rerank_cache_gm761r2_shuf_l6"))
        p = self.sh("gate")
        self.assertNotEqual(p.returncode, 0)
        self.assertIn("rerank_cache_gm761r3_l6 (run the ce stage)", self.summary())
        self.assertEqual([l for l in self.calls("PY") if "gm761_d6_diag.py" in l], [])

    def test_round_2_gate_is_unchanged_with_round_unset_or_r2(self):
        for rd in (None, "r2"):
            with self.subTest(rd):
                shutil.rmtree(self.out, ignore_errors=True)
                self.log.write_text("")
                env = {"ROUND": rd} if rd else {}
                self.env.pop("ROUND", None)
                (self.work / "rerank_cache_gm761r2_l6").mkdir(exist_ok=True)
                (self.work / "rerank_cache_gm761r2_qat").mkdir(exist_ok=True)
                (self.work / "rerank_cache_gm761r2_shuf_l6").mkdir(exist_ok=True)
                p = self.sh("gate", GM761_OUT=self.root / "r2out", **env)
                self.assertEqual(p.returncode, 0, p.stderr)
                [call] = [l for l in self.calls("PY") if "gm761_d6_diag.py" in l]
                self.assertTrue(call.endswith(f"--cand-run runs/{CAND} --shuf-run runs/{SHUF}"), call)
                self.assertTrue((self.root / "r2out" / "summary.txt").exists())


@unittest.skipUnless(sys.platform == "darwin", "the ce stage clones caches with `cp -c` (APFS)")
class R3Ce(R3Harness):
    def test_r3_ce_scores_the_r3_runs_into_the_r3_caches(self):
        for arm in (CAND3, SHUF3):
            d = self.work / "runs" / arm / "gin"
            d.mkdir(parents=True)
            (d / "manifest.json").write_text("{}")
        for base in ("rerank_cache_gm761", "rerank_cache_gm741_qat"):
            (self.work / base).mkdir()
        p = self.sh("ce", STUB_NEW_PAIRS=0)
        self.assertEqual(p.returncode, 0, p.stderr + self.summary())
        for c in R3_CACHES:
            self.assertTrue((self.work / c).is_dir(), c)
        self.assertFalse((self.work / "rerank_cache_gm761r2_l6").exists())
        self.assertIn("CE DONE", self.summary())


class R3Quant(R3Harness):
    def setUp(self):
        super().setUp()
        self.s0()

    def quant(self, *extra, **env):
        return self.sh("quant", "--run", "R", *extra, **env)

    def noqat(self):
        return (self.root / "stub.log.noqat").read_text().strip()

    def test_r3_quant_calls_gm737_with_no_qat_naming_the_soup_run_and_no_qat_args(self):
        p = self.quant(STUB_RECIPE=1)
        self.assertEqual(p.returncode, 0, p.stderr + self.summary())
        self.assertEqual(self.calls("GM737"), [f"GM737 route=cre2 out={self.r3} args=quant --run R"])
        self.assertEqual(self.noqat(), "the soup run R")

    def test_r3_quant_refuses_qat_run_and_qat_steps_before_any_summary_or_gm737_call(self):
        for extra, env in ((("--qat-run", "Q"), {}), (("--qat-steps", "5"), {}), ((), {"QAT_STEPS": "9"})):
            with self.subTest(extra=extra, env=env):
                shutil.rmtree(self.r3)
                self.s0()
                p = self.quant(*extra, **env)
                self.assertEqual(p.returncode, 2)
                self.assertIn("no QAT branch", p.stderr)
                self.assertEqual(self.calls("GM737"), [])
                self.assertFalse((self.r3 / "summary.txt").exists())

    def test_a_q1_q2_miss_exit_3_of_gm737_is_stop_quant_with_exit_3(self):
        p = self.quant(STUB_GM737_RC=3)
        self.assertEqual(p.returncode, 3)
        self.assertIn("STOP quant: Q1, Q1b and Q2 missed on the soup run", self.summary())
        self.assertNotIn("FAILED", self.summary())

    def test_any_other_gm737_failure_is_failed_not_a_stop(self):
        for rc in (1, 5):
            with self.subTest(rc=rc):
                shutil.rmtree(self.r3)
                self.s0()
                p = self.quant(STUB_GM737_RC=rc)
                self.assertNotIn(p.returncode, (0, 3), p.stderr)
                self.assertIn(f"gm737 quant exit {rc}", self.summary())
                self.assertIn("FAILED at stage", self.summary())
                self.assertNotIn("STOP quant", self.summary())

    def test_a_missing_recipe_json_after_exit_0_is_stop_quant_exit_3(self):
        p = self.quant()
        self.assertEqual(p.returncode, 3)
        self.assertIn(f"STOP quant: no {self.r3}/quant/recipe.json", self.summary())

    def test_quant_still_needs_a_passing_s0_in_the_r3_dir(self):
        self.s0(**{"pass": False})
        p = self.quant()
        self.assertNotEqual(p.returncode, 0)
        self.assertIn("no passing", self.summary())
        self.assertEqual(self.calls("GM737"), [])

    def test_round_2_quant_does_not_set_gm737_no_qat_and_keeps_its_exit_codes(self):
        self.env.pop("ROUND")
        self.out = self.root / "r2q"
        self.env["GM761_OUT"] = str(self.out)
        self.s0()
        p = self.sh("quant", "--run", "R", "--qat-steps", "5")
        self.assertEqual(p.returncode, 0, p.stderr)
        self.assertEqual(self.noqat(), "unset")
        p = self.sh("quant", "--run", "R", STUB_GM737_RC=3)
        self.assertEqual(p.returncode, 3)
        self.assertNotIn("STOP quant", self.summary())


class R3Soup(R3Harness):
    DEV = {"lams": {"0.5": {"mrr": 0.57035, "nameMrr": 0.2}, "0.6": {"mrr": 0.565, "nameMrr": 0.22}}}
    SEL = {"chosen": 0.6, "repro": {"lam": 0.5, "mrr": 0.57035, "want": 0.57035, "tol": 0.0005, "pass": True}}
    EXPORT = {"cp": {"pass": True}, "soup": {"lam": 0.6, "FEqualsBase": True, "NEqualsBase": False}}
    CM = {"cm": {"pass": True, "onnxMaxCosDist": 1e-12}, "slam": {"pass": True, "devMrr": 0.5, "ortMrr": 0.5}, "pass": True}

    def setUp(self):
        super().setUp()
        self.f_run = self.root / "F-run"
        self.n_run = self.root / "N-run"
        self.r2_s0()
        self.fixtures = {}
        for name, body in (("dev", self.DEV), ("select", self.SEL), ("export", self.EXPORT), ("cm", self.CM)):
            self.fixtures[name] = self.root / f"stub-{name}.json"
            self.fixtures[name].write_text(json.dumps(body))

    def soup(self, sel=None, cm=None, **env):
        if sel is not None:
            self.fixtures["select"].write_text(json.dumps(sel))
        if cm is not None:
            self.fixtures["cm"].write_text(json.dumps(cm))
        return self.sh("soup", GM737_FINAL=self.f_run, GM761_N_RUN=self.n_run, GM761_NAMES=self.root / "names",
                       STUB_SOUP_DEV=self.fixtures["dev"], STUB_SOUP_SELECT=self.fixtures["select"],
                       STUB_SOUP_EXPORT=self.fixtures["export"], STUB_SOUP_CM=self.fixtures["cm"], **env)

    def soup_calls(self):
        return [l for l in self.calls("PY") if "soup.py" in l]

    def sub(self, name):
        [c] = [l for l in self.soup_calls() if f"soup.py {name} " in l]
        return c

    def test_the_stage_runs_dev_select_mix_cm_in_order_and_copies_s0_with_its_sha(self):
        import hashlib
        p = self.soup()
        self.assertEqual(p.returncode, 0, p.stderr + self.summary())
        self.assertEqual([l.split("soup.py ")[1].split()[0] for l in self.soup_calls()], ["dev", "select", "mix", "cm"])
        self.assertEqual(json.loads((self.r3 / "s0.json").read_text()), json.loads((self.r2 / "s0.json").read_text()))
        sha = hashlib.sha256((self.r2 / "s0.json").read_bytes()).hexdigest()
        self.assertEqual((self.r3 / "s0.sha256").read_text().split()[0], sha)
        self.assertIn(f"sha256 {sha}", self.summary())
        self.assertIn("soup done: quant --run", self.summary())
        self.assertTrue((self.r3 / "cm.json").exists())

    def test_select_gets_c_fn_from_s0_and_the_p1_reproduction_settings(self):
        self.assertEqual(self.soup().returncode, 0)
        sel = self.sub("select")
        self.assertIn("--f-mrr 0.561 --f-name-mrr 0.15", sel)
        self.assertIn("--repro-lam 0.5 --repro-mrr 0.57035 --repro-tol 0.0005", sel)

    def test_dev_gets_the_lam_grid_f_and_n_runs_and_soup_lams_overrides_it(self):
        self.assertEqual(self.soup().returncode, 0)
        dev = self.sub("dev")
        self.assertIn(f"--f-run {self.f_run} --n-run {self.n_run}", dev)
        self.assertIn("--lams 0.5,0.6,0.7,0.8", dev)
        self.log.write_text("")
        self.assertEqual(self.soup(SOUP_LAMS="0.4,0.9").returncode, 0)
        self.assertIn("--lams 0.4,0.9", self.sub("dev"))

    def test_mix_gets_the_chosen_lam_and_writes_into_soup_run_and_cm_gets_the_same_run(self):
        self.assertEqual(self.soup().returncode, 0)
        mix, cm = self.sub("mix"), self.sub("cm")
        self.assertIn("--lam 0.6", mix)
        self.assertTrue(mix.endswith(f"--out {self.r3}/soup-run"), mix)
        self.assertIn(f"--run {self.r3}/soup-run --select {self.r3}/soup/soup_select.json --out {self.r3}/cm.json", cm)

    def test_a_failed_reproduction_stops_with_exit_2_before_mix(self):
        bad = dict(self.SEL, repro={**self.SEL["repro"], "mrr": 0.50, "pass": False})
        p = self.soup(sel=bad, STUB_SELECT_RC=2)
        self.assertEqual(p.returncode, 2)
        self.assertIn("STOP soup: lam 0.5 does not reproduce P1", self.summary())
        self.assertEqual([l for l in self.soup_calls() if " mix " in l or " cm " in l], [])

    def test_no_eligible_lam_stops_with_exit_2_before_mix(self):
        p = self.soup(sel=dict(self.SEL, chosen=None), STUB_SELECT_RC=2)
        self.assertEqual(p.returncode, 2)
        self.assertIn("STOP soup: no eligible lam", self.summary())
        self.assertEqual([l for l in self.soup_calls() if " mix " in l or " cm " in l], [])

    def test_select_exit_codes_other_than_0_and_2_fail_the_stage(self):
        p = self.soup(STUB_SELECT_RC=1)
        self.assertNotIn(p.returncode, (0, 2))
        self.assertIn("FAILED at stage soup select", self.summary())

    def test_a_failing_cm_stops_the_stage_and_never_says_done(self):
        for what, cm in (("pass false", {**self.CM, "pass": False}), ("pass not literally true", {**self.CM, "pass": "yes"})):
            with self.subTest(what):
                shutil.rmtree(self.r3, ignore_errors=True)
                self.r2_s0()
                p = self.soup(cm=cm)
                self.assertNotEqual(p.returncode, 0)
                self.assertIn("STOP soup: C-M or S-lam failed", self.summary())
                self.assertNotIn("soup done", self.summary())

    def test_a_missing_or_failing_round_2_s0_stops_before_any_soup_call(self):
        for what in ("missing", "failing"):
            with self.subTest(what):
                shutil.rmtree(self.r3, ignore_errors=True)
                self.log.write_text("")
                if what == "missing":
                    (self.r2 / "s0.json").unlink()
                else:
                    self.r2_s0(**{"pass": False})
                p = self.soup()
                self.assertNotEqual(p.returncode, 0)
                self.assertIn("soup: no passing round-2", self.summary())
                self.assertEqual(self.soup_calls(), [])
                self.assertFalse((self.r3 / "s0.json").exists())

    def test_the_s0_is_read_from_gm761_r2_out_when_set(self):
        alt = self.root / "r2-elsewhere"
        alt.mkdir()
        (alt / "s0.json").write_text(json.dumps({"pass": True, "cfn": {"mrr": 0.7, "nameMrr": 0.4}}))
        self.assertEqual(self.soup(GM761_R2_OUT=alt).returncode, 0)
        self.assertIn("--f-mrr 0.7 --f-name-mrr 0.4", self.sub("select"))

    def test_f_and_n_runs_default_to_the_only_matching_pulled_dir(self):
        runs = self.root / "gm" / "gpu-runs"
        (runs / "gm737-cre-final-x-1").mkdir(parents=True)
        (runs / "gm761-cre2-final-y-1").mkdir()
        self.env.pop("GM737_FINAL", None)
        p = self.sh("soup", STUB_SOUP_DEV=self.fixtures["dev"], STUB_SOUP_SELECT=self.fixtures["select"],
                    STUB_SOUP_EXPORT=self.fixtures["export"], STUB_SOUP_CM=self.fixtures["cm"])
        self.assertEqual(p.returncode, 0, p.stderr + self.summary())
        self.assertIn(f"--f-run {runs}/gm737-cre-final-x-1 --n-run {runs}/gm761-cre2-final-y-1", self.sub("dev"))

    def test_two_pulled_dirs_without_the_variable_fail_naming_it(self):
        runs = self.root / "gm" / "gpu-runs"
        runs.mkdir(parents=True)
        (runs / "gm737-cre-final-x-1").mkdir()
        (runs / "gm761-cre2-final-y-1").mkdir()
        (runs / "gm761-cre2-final-y-2").mkdir()
        p = self.sh("soup", STUB_SOUP_DEV=self.fixtures["dev"], STUB_SOUP_SELECT=self.fixtures["select"],
                    STUB_SOUP_EXPORT=self.fixtures["export"], STUB_SOUP_CM=self.fixtures["cm"])
        self.assertNotEqual(p.returncode, 0)
        self.assertIn("2 pulled gm761-cre2-final-* runs; set GM761_N_RUN", self.summary())
        self.assertEqual(self.soup_calls(), [])


# ---------------------------------------------------------------------------- fallback G (ROUND=r3g)
CAND3G, SHUF3G = "gm761-cre3g-int8sq-structured", "gm761-cre3g-shuf-int8sq-structured"
R3G_CACHES = ("rerank_cache_gm761r3g_l6", "rerank_cache_gm761r3g_qat", "rerank_cache_gm761r3g_shuf_l6")


class R3gHarness(Harness):
    """ROUND=r3g with GM761_DATA under the temp dir: OUT is <data>/measure-r3g; the inherited GM761_OUT is a decoy."""

    def setUp(self):
        super().setUp()
        self.data = self.root / "g761"
        self.r2 = self.data / "measure"
        self.r3 = self.data / "measure-r3"
        self.r3g = self.data / "measure-r3g"
        self.decoy = self.root / "decoy-out"
        self.out = self.r3g
        self.env.update(ROUND="r3g", GM761_DATA=str(self.data), GM761_OUT=str(self.decoy), GMESH_DATA=str(self.root / "gm"))
        for k in ("GM761_R3G_OUT", "GM761_R3_OUT", "GM761_R2_OUT"):
            self.env.pop(k, None)

    def r2_s0(self, **over):
        s0 = {"pass": True, "cfn": {"mrr": 0.561, "nameMrr": 0.15}}
        s0.update(over)
        self.r2.mkdir(parents=True, exist_ok=True)
        (self.r2 / "s0.json").write_text(json.dumps(s0))
        return self.r2 / "s0.json"


class R3gOutAndUsage(R3gHarness):
    def test_out_defaults_to_measure_r3g_and_gm761_r3g_out_overrides_it(self):
        p = self.sh("gate")
        self.assertNotEqual(p.returncode, 0)  # no caches; the point is where the summary lands
        self.assertTrue((self.r3g / "summary.txt").exists())
        self.assertFalse(self.decoy.exists())
        alt = self.root / "alt3g"
        self.sh("gate", GM761_R3G_OUT=alt)
        self.assertTrue((alt / "summary.txt").exists())

    def test_it_refuses_round_2s_and_round_3s_dirs(self):
        for name, d, env in (("r2", self.r2, {}), ("r3", self.r3, {}),
                             ("r2 by GM761_R2_OUT", self.root / "elsewhere", {"GM761_R2_OUT": self.root / "elsewhere"}),
                             ("r3 by GM761_R3_OUT", self.root / "else3", {"GM761_R3_OUT": self.root / "else3"})):
            with self.subTest(name):
                d.mkdir(parents=True, exist_ok=True)
                p = self.sh("gate", GM761_R3G_OUT=d, **env)
                self.assertEqual(p.returncode, 2, p.stderr)
                self.assertIn("is another round's dir", p.stderr)
                self.assertFalse((d / "summary.txt").exists())

    def test_it_refuses_a_symlink_to_round_2s_dir(self):
        self.r2.mkdir(parents=True)
        link = self.root / "link-to-r2"
        link.symlink_to(self.r2)
        p = self.sh("gate", GM761_R3G_OUT=link)
        self.assertEqual(p.returncode, 2)
        self.assertIn("another round's dir", p.stderr)

    def test_only_quant_runs_ce_gate_are_commands(self):
        for cmd in ("pre", "freeze", "soup", "bogus", ""):
            with self.subTest(cmd):
                p = self.sh(*([cmd] if cmd else []))
                self.assertEqual(p.returncode, 2)
                self.assertIn("usage: ROUND=r3g run_measure.sh quant", p.stderr)
                self.assertNotIn("soup", p.stderr)
                self.assertNotIn("freeze", p.stderr)
        self.assertFalse(self.r3g.exists())

    def test_the_round_names_r2_and_r3_are_still_accepted_next_to_r3g(self):
        p = self.sh("gate", ROUND="r4")
        self.assertEqual(p.returncode, 2)
        self.assertIn("ROUND must be r2 or r3", p.stderr)


class R3gQuant(R3gHarness):
    def quant(self, *extra, **env):
        return self.sh("quant", "--run", "R", *extra, **env)

    def test_a_reproduced_dev_copies_s0_runs_repro_dev_first_then_gm737_with_route_cre3(self):
        s0 = self.r2_s0()
        p = self.quant("--qat-steps", "7", "--qat-run", "Q")
        self.assertEqual(p.returncode, 0, p.stderr + self.summary())
        self.assertEqual((self.r3g / "s0.json").read_bytes(), s0.read_bytes())
        import hashlib
        self.assertEqual((self.r3g / "s0.sha256").read_text().strip(), hashlib.sha256(s0.read_bytes()).hexdigest())
        order = [l.split()[0] + (" repro" if "repro_dev.py" in l else "") for l in self.calls()
                 if "repro_dev.py" in l or l.startswith("GM737 ")]
        self.assertEqual(order, ["PY repro", "GM737"])
        [call] = [l for l in self.calls("PY") if "repro_dev.py" in l]
        self.assertTrue(call.endswith(f"repro_dev.py --run R --final {self.repo}/eval/training/gm761/final_configs_cre3.json "
                                      f"--route cre3 --out {self.r3g}/repro_dev.json"), call)
        self.assertEqual(self.calls("GM737"), [f"GM737 route=cre3 out={self.r3g} args=quant --run R --qat-run Q --qat-steps 7"])
        self.assertNotIn("STOP", self.summary())

    def test_a_reproduce_miss_stops_with_exit_2_and_never_calls_gm737(self):
        self.r2_s0()
        p = self.quant(STUB_REPRO_RC=2)
        self.assertEqual(p.returncode, 2)
        self.assertIn("STOP quant r3g", self.summary())
        self.assertEqual(self.calls("GM737"), [])
        self.assertNotIn("FAILED", self.summary())

    def test_round_2s_s0_must_pass_before_anything_runs(self):
        for s0 in ({"pass": False}, None):
            with self.subTest(s0=s0):
                shutil.rmtree(self.data, ignore_errors=True)
                if s0 is not None:
                    self.r2_s0(**s0)
                p = self.quant()
                self.assertNotEqual(p.returncode, 0)
                self.assertIn("no passing round-2", self.summary())
                self.assertEqual(self.calls("GM737"), [])
                self.assertEqual([l for l in self.calls("PY") if "repro_dev.py" in l], [])

    def test_round_3_and_round_2_quant_are_unchanged(self):
        self.env["ROUND"] = "r3"
        self.r2_s0()
        self.r3.mkdir(parents=True)
        (self.r3 / "s0.json").write_text(json.dumps({"pass": True}))
        self.assertEqual(self.quant(STUB_RECIPE=1).returncode, 0)
        self.assertEqual(self.calls("GM737"), [f"GM737 route=cre2 out={self.r3} args=quant --run R"])
        self.assertEqual([l for l in self.calls("PY") if "repro_dev.py" in l], [])
        self.env.pop("ROUND")
        self.log.write_text("")
        out2 = self.root / "r2q"
        out2.mkdir()
        (out2 / "s0.json").write_text(json.dumps({"pass": True}))
        p = self.sh("quant", "--run", "R", GM761_OUT=out2)
        self.assertEqual(p.returncode, 0, p.stderr)
        self.assertEqual(self.calls("GM737"), [f"GM737 route=cre2 out={out2} args=quant --run R"])
        self.assertEqual([l for l in self.calls("PY") if "repro_dev.py" in l], [])


class R3gGate(R3gHarness):
    def test_gate_uses_the_r3g_caches_arms_and_margin_and_no_cm_json(self):
        for c in R3G_CACHES:
            (self.work / c).mkdir()
        p = self.sh("gate", STUB_DIAG_RC=0)
        self.assertEqual(p.returncode, 0, p.stderr + self.summary())
        [call] = [l for l in self.calls("PY") if "gm761_d6_diag.py" in l]
        self.assertIn(f"--out-dir {self.r3g}/gate --arms {Gate.ARMS} ", call)
        self.assertIn(f"--cand-run runs/{CAND3G} --shuf-run runs/{SHUF3G}", call)
        for c, flag in zip(R3G_CACHES, ("--cand-l6-cache-dir", "--cand-qat-cache-dir", "--shuf-l6-cache-dir")):
            self.assertIn(f"{flag} {self.work}/{c}", call)
        self.assertIn("--misled-margin 1.5", call)
        self.assertNotIn("--cm-json", call)
        self.assertNotIn("gm761r3_", call)
        self.assertNotIn("gm761r2", call)

    def test_gate_needs_the_r3g_caches_not_round_3s(self):
        for c in R3_CACHES:
            (self.work / c).mkdir()
        p = self.sh("gate")
        self.assertNotEqual(p.returncode, 0)
        self.assertIn("rerank_cache_gm761r3g_l6 (run the ce stage)", self.summary())
        self.assertEqual([l for l in self.calls("PY") if "gm761_d6_diag.py" in l], [])


class R3gRuns(R3gHarness):
    def test_runs_registers_the_cre3g_arms(self):
        q = self.r3g / "quant"
        q.mkdir(parents=True)
        (q / "recipe.json").write_text(json.dumps({"modelDir": "/models/cand-int8"}))
        p = self.sh("runs", "--run", "R")
        self.assertEqual(p.returncode, 0, p.stderr + self.summary())
        reg = [l for l in self.calls("PY") if "register_arms.py embed" in l]
        self.assertEqual(len(reg), 2)
        self.assertIn(f"--name {CAND3G} --base cre --src /models/cand-int8 --role quality", reg[0])
        self.assertIn(f"--name {SHUF3G} --base cre --src {self.r3g}/quant/shuffled/coderankembed-int8-sq-s7 --role informational", reg[1])


@unittest.skipUnless(sys.platform == "darwin", "the ce stage clones caches with `cp -c` (APFS)")
class R3gCe(R3gHarness):
    def test_ce_scores_the_r3g_runs_into_the_r3g_caches(self):
        for arm in (CAND3G, SHUF3G):
            d = self.work / "runs" / arm / "gin"
            d.mkdir(parents=True)
            (d / "manifest.json").write_text("{}")
        for base in ("rerank_cache_gm761", "rerank_cache_gm741_qat"):
            (self.work / base).mkdir()
        p = self.sh("ce", STUB_NEW_PAIRS=0)
        self.assertEqual(p.returncode, 0, p.stderr + self.summary())
        for c in R3G_CACHES:
            self.assertTrue((self.work / c).is_dir(), c)
        self.assertFalse((self.work / "rerank_cache_gm761r3_l6").exists())
        self.assertIn("CE DONE", self.summary())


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
