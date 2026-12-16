#!/usr/bin/env python3
"""GM-457 job TOMLs for the GM-730 routes (docs/design/GM-730-gpu-training-routes.md,
sections 1, 5 and 7: D7a, one job per stage, every input a `[[data]]` set).

Jobs (eval/gpu/jobs/gm730-<job>.toml):
    rr-teacher            score_teacher.py over the train + dev windows and the C-T pairs
    rr-grid, rr-final     train_ce.py: 8-config dev grid; frozen config + shuffled-teacher control
    jina-grid, jina-final train_encoder.py --model jina: 4 full + 4 LoRA; frozen config + shuffled control
    gte-grid, gte-final   train_encoder.py --model gte-small: 6 configs; frozen config + shuffled control
    rr-qat                train_ce.py --stage qat: quantization-aware fine-tune of the RR final model
                          (docs/design/GM-734-rr-qat.md), started from that run's onnx-fp32 export
    jabs-grid, jabs-final route jabs (docs/design/GM-738-absent-negatives.md, sections 2.3 and 3):
                          J's frozen config plus the absent term, lambda grid {0, 0.5, 2, 8};
                          written as gm738-jabs-*.toml (its own ledger in budget.py), data set
                          gm738-absent-v1 ($GM738_ABSENT), no teacher (alpha 0); needs
                          --s0 <s0.json> with "pass": true (S0, run_measure.sh jobs --m2)
    cre-grid, cre-final   route cre (docs/design/GM-737-cre-finetune.md, sections 3 and 4):
                          train_encoder.py --model cre (CodeRankEmbed: CLS pooling, query prefix),
                          J's frozen settings at lr {1e-5, 2e-5}, alpha 0, no teacher data set;
                          written as gm737-cre-*.toml (its own ledger in budget.py)
    cre-qat               train_encoder.py --model cre --stage qat from a pulled gm737-cre-final
                          run's weights/model.safetensors, shipped as $GM737_INIT (section 5, Q3)
    cre2-grid, cre2-final route cre2 (docs/design/GM-761-round2.md, sections 2, 4 and 5): route cre
                          plus the GM-761 name rows (data set gm761-names-v1, $GM761_NAMES) and
                          --select name; grid = full lr 1e-5 vs LoRA r16 lr 2e-4 on NomicBert's
                          five Linear names; written as gm761-cre2-*.toml (its own ledger)
    cre2-qat              as cre-qat from a pulled gm761-cre2-final run, shipped as $GM761_INIT
    cre3-final, cre3-qat  route cre3 (docs/design/GM-761-round3.md section 6, fallback G): route cre2's data and
                          full lr 1e-5 config with --select fixed --epoch 1; the final's entry is
                          eval/training/gm761/final_configs_cre3.json; gm761-cre3-*.toml, ledger gm761
A grid job has one step per config, named as `grid(route)` names it; a final
job's steps are `final` and `shuffled`, with the args frozen in
final_configs.json (freeze.py). `max_minutes` is the section 5 table and is
shared by all attempts of a job (`max_minutes_scope = "job"`: a relaunch gets
what the earlier attempts left). Every step carries `--job-steps` (this step
and the ones after it) and `--eta-limit-minutes` (2x the job's section 5
estimate), so the S2 probe stops the job when its ETA is over the limit.
Without the teacher (C-T failed), `--no-teacher` keeps the alpha = 0 configs
(route gte, which has none, gets one per learning rate) and drops the teacher
data set; those jobs are `gm730-<route>-grid-nt` / `-final-nt`.
`--family g6e|g6` writes the same job for another GPU family when g5 spot capacity
is short: `gm730-<job>-<family>.toml`, pinned to that family's sizes by
`instance_types`, with `max_minutes` and `--eta-limit-minutes` scaled by the
family's time factor relative to g5 (FAMILIES). The g5 jobs carry no
`instance_types` and run on config.toml's types.
Before launching any job: `budget.py check --job <toml>` (S3 and route caps).

usage: make_jobs.py teacher [--family F] [--out-dir DIR]
       make_jobs.py grid --route rr|jina|gte|jabs|cre|cre2 [--no-teacher] [--s0 s0.json] [--family F] [--out-dir DIR]
       make_jobs.py final --route rr|jina|gte|jabs|cre|cre2|cre3 --final final_configs.json [--no-teacher] [--s0 s0.json]
                    [--family F] [--out-dir DIR]
       make_jobs.py qat --init-run <pulled rr-final run dir> [--family F] [--out-dir DIR]
       make_jobs.py qat --route cre|cre2|cre3 --init-run <pulled gm737-cre-final | gm761-cre2-final run dir> [--steps N]
                    [--family F] [--out-dir DIR]
"""

import argparse
import json
import math
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]
sys.path.append(str(REPO / "eval"))
import gmesh_data  # noqa: E402  (eval/gmesh_data.py)

JOBS = REPO / "eval" / "gpu" / "jobs"
REL = "eval/training/gm730"
REQUIREMENTS = f"{REL}/requirements-linux-cu121.txt"
SEED = "730"
CHECKPOINT_MINUTES = 10
GRACE_SECONDS = 30
MAX_ATTEMPTS = 5
MAX_MINUTES = {"rr-teacher": 60, "rr-grid": 190, "rr-final": 60, "jina-grid": 395, "jina-final": 180,
               "gte-grid": 140, "gte-final": 60, "rr-qat": 60, "jabs-grid": 240, "jabs-final": 180,
               "cre-grid": 140, "cre-final": 180, "cre-qat": 90, "cre2-grid": 180, "cre2-final": 230, "cre2-qat": 90,
               "cre3-final": 230, "cre3-qat": 90}
# S2: 2x the section 5 estimate (instance-hours) of each job, in minutes; rr-grid is
# the measured bf16 job ETA (156 min) plus margin; gte-grid is the measured probe ETA
# (111 min) plus margin; jina-grid is the g6e probe ETA without checkpointing (139.5 min)
# x 1.4 for --grad-checkpoint = 195 min, +11% (ETA limit) and +22% (max_minutes):
# 216/237 min on g6e, i.e. 360/395 on g5. rr-qat's probe forecasts the whole process (elapsed,
# training, dev rows, export), so its limit is max_minutes less boot (BOOT_MINUTES 5 in
# budget.py) and 3 min of margin
ETA_LIMIT_MINUTES = {"rr-teacher": 48, "rr-grid": 170, "rr-final": 48, "jina-grid": 360, "jina-final": 180,
                     "gte-grid": 125, "gte-final": 48, "rr-qat": 52, "jabs-grid": 210, "jabs-final": 150,
                     "cre-grid": 125, "cre-final": 150, "cre-qat": 82, "cre2-grid": 160, "cre2-final": 200,
                     "cre2-qat": 82, "cre3-final": 200, "cre3-qat": 82}
NO_TEACHER_SUFFIX = "-nt"
# Per GPU family: the instance types a job is pinned to (None: config.toml's, the g5 sizes)
# and the job's expected wall time relative to g5 (A10G), which scales max_minutes and
# --eta-limit-minutes. Only the xlarge/2xlarge sizes fit the 8-vCPU G/VT spot quota.
FAMILIES = {
    "g5": {"instance_types": None, "time_factor": 1.0},
    "g6e": {"instance_types": ["g6e.xlarge", "g6e.2xlarge"], "time_factor": 0.6},  # L40S 48 GB
    "g6": {"instance_types": ["g6.xlarge", "g6.2xlarge"], "time_factor": 1.6},  # L4 24 GB
}
DEFAULT_FAMILY = "g5"
ROUTES = ("rr", "jina", "gte")  # the GM-730 routes, whose job TOMLs are committed
ALL_ROUTES = ROUTES + ("jabs", "cre", "cre2", "cre3")
NO_TEACHER_ROUTES = ("jabs", "cre", "cre2", "cre3")  # alpha 0 by design: no teacher data set, whatever --no-teacher says
CRE_ROUTES = ("cre", "cre2", "cre3")
ENTRY = {"rr": f"{REL}/train_ce.py", "jina": f"{REL}/train_encoder.py", "gte": f"{REL}/train_encoder.py",
         "jabs": f"{REL}/train_encoder.py", "cre": f"{REL}/train_encoder.py", "cre2": f"{REL}/train_encoder.py",
         "cre3": f"{REL}/train_encoder.py"}
COMMON = {
    "rr": ["--epochs", "2", "--batch", "32", "--max-len", "256", "--bf16", "--seed", SEED],
    "jina": ["--model", "jina", "--epochs", "2", "--batch", "32", "--docs-per-query", "8",
             "--max-len-doc", "256", "--max-len-query", "64", "--bf16", "--grad-checkpoint", "--seed", SEED],
    "gte": ["--model", "gte-small", "--epochs", "3", "--batch", "64", "--docs-per-query", "8",
            "--max-len-doc", "256", "--max-len-query", "64", "--bf16", "--seed", SEED],
}
COMMON["jabs"] = list(COMMON["jina"])
COMMON["cre"] = ["--model", "cre"] + COMMON["jina"][2:]  # J's settings and seed, CodeRankEmbed
# route cre2: CRE-ft's dev MRR (gm737-cre-final) is the reference of the --select name band
CRE2_MRR_REF = "0.56357"
CRE2_MRR_BAND = "0.010"
COMMON["cre2"] = COMMON["cre"] + ["--names-dir", "$GM761_NAMES", "--select", "name",
                                  "--mrr-ref", CRE2_MRR_REF, "--mrr-band", CRE2_MRR_BAND]
# route cre3 (round-3 fallback G): route cre2's data, the grid's epoch 1 kept as is (--select fixed)
CRE3_EPOCH = "1"
COMMON["cre3"] = COMMON["cre"] + ["--names-dir", "$GM761_NAMES", "--select", "fixed", "--epoch", CRE3_EPOCH]
# J's frozen config (gm730-jina-final, full-lr1e-5-a0) and the absent-term grid of route jabs
J_FROZEN = ["--mode", "full", "--lr", "1e-5", "--tau", "0.05", "--alpha", "0"]
JABS_LAMBDAS = ("0", "0.5", "2", "8")
LORA_TARGETS = "query,key,value,dense,up_gated_layer,down_layer"  # the six Linear names of JinaBert (M9)
CRE_LORA_TARGETS = "Wqkv,out_proj,fc11,fc12,fc2"  # the five Linear names of a NomicBert layer
CONTROL = {"rr": "shuffled-teacher", "jina": "shuffled", "gte": "shuffled", "jabs": "shuffled", "cre": "shuffled",
           "cre2": "shuffled", "cre3": "shuffled"}
SNAPSHOT = {"rr-teacher": "gte-mb", "rr": "l6", "jina": "jina", "gte": "gte-small", "jabs": "jina", "cre": "cre",
            "cre2": "cre", "cre3": "cre"}
# route cre: J's two best full configs (alpha 0); lr 1e-5 is J_FROZEN
CRE_LRS = ("1e-5", "2e-5")
# cre-qat (GM-737 section 5): fp32 self-distillation from the final weights
CRE_QAT_SEED = "737"
CRE_QAT = ["--lr", "1e-5", "--batch", "32", "--max-len-doc", "256", "--max-len-query", "64", "--seed", CRE_QAT_SEED]
# Default --steps: two passes over the 54,056 QAT texts (33,456 train nodes + 20,600 train queries)
# at --batch 32, 2 x 1,690 steps. At the estimated 0.44 s/step on g5 (J's probe, 1.18 s per ~256
# bf16 texts, x3 for fp32 fake quant, per 32 texts) that is ~25 min of training; with ~9 min of
# load, teacher pass and export the job ETA stays under cre-qat's 82-minute limit while the
# step takes up to ~1.3 s, and the S2 probe stops the job (exit 76) beyond that.
CRE_QAT_STEPS = 3380
# cre-final: the CPU minutes per step of export, C-P and Q0 (R1 int8 + C-P2 dev MRR) that the S2
# probe adds to the job ETA (--export-minutes). ~12 min on the laptop; x3 for the instance CPU
# (4-8 vCPUs of g5/g6/g6e xlarge-2xlarge), not scaled by the GPU family's time factor.
CRE_FINAL_EXPORT_MINUTES = 36


def local(name, env, *parts):
    """A local_root: `$env` or the data root's `name`, joined with `parts`, written as
    `$GMESH_DATA/...` under the data root (gpu_train.py expands it), else absolute or `~/...`."""
    return gmesh_data.collapse(gmesh_data.subdir(name, env).joinpath(*parts))



def gm761_names():
    return {"name": "gm761-names-v1", "env": "GM761_NAMES", "local_root": local("gm761", "GM761_DATA", "names-v1"),
            "include": ["train.jsonl", "dev.jsonl", "manifest.json"]}


def gm738_absent():
    return {"name": "gm738-absent-v1", "env": "GM738_ABSENT", "local_root": local("gm738", "GM738_DATA", "absent-v1"),
            "include": ["train.jsonl", "dev.jsonl", "manifest.json"]}

def grid(route, teacher=True):
    """[(config name, args)] of the route's pre-registered dev grid (section 1)."""
    if route == "rr":
        out = [(f"lr{lr}-tt{tt}-a{a}", ["--lr", lr, "--tau-t", tt, "--alpha", a])
               for lr in ("2e-5", "5e-5") for tt in ("1", "2") for a in ("0", "0.5")]
    elif route == "jina":
        out = [(f"full-lr{lr}-a{a}", ["--mode", "full", "--lr", lr, "--tau", "0.05", "--alpha", a])
               for lr in ("1e-5", "2e-5") for a in ("0", "0.5")]
        out += [(f"lora-r{r}-a{a}", ["--mode", "lora", "--rank", r, "--lora-targets", LORA_TARGETS,
                                     "--lr", "2e-4", "--tau", "0.05", "--alpha", a])
                for r in ("16", "32") for a in ("0", "0.5")]
    elif route == "gte":
        out = [(f"lr{lr}-a{a}", ["--lr", lr, "--tau", "0.05", "--alpha", a])
               for lr in ("2e-5", "5e-5", "1e-4") for a in ("0.5", "1.0")]
    elif route == "jabs":
        # abs-l0 keeps J's selection rule (best MRR) and forwards no absent row: the J replica
        out = [(f"abs-l{lam}", J_FROZEN + ["--absent-dir", "$GM738_ABSENT", "--absent-weight", lam]
                + (["--select", "absent"] if lam != "0" else [])) for lam in JABS_LAMBDAS]
    elif route == "cre":
        out = [(f"full-lr{lr}-a0", ["--mode", "full", "--lr", lr, "--tau", "0.05", "--alpha", "0"]) for lr in CRE_LRS]
    elif route == "cre2":
        out = [("full-lr1e-5-names", list(J_FROZEN)),
               ("lora-r16-lr2e-4-names", ["--mode", "lora", "--rank", "16", "--lora-targets", CRE_LORA_TARGETS,
                                          "--lr", "2e-4", "--tau", "0.05", "--alpha", "0"])]
    else:
        raise SystemExit(f"unknown route {route}")
    if not teacher and route == "rr":
        raise SystemExit("route rr distils the teacher; it has no form without it")
    if not teacher and route == "gte":
        out = [(f"lr{lr}-a0", ["--lr", lr, "--tau", "0.05", "--alpha", "0"]) for lr in ("2e-5", "5e-5", "1e-4")]
    if not teacher:
        out = [(n, a) for n, a in out if a[a.index("--alpha") + 1] == "0"]
        if not out:
            raise SystemExit(f"route {route}: no alpha = 0 config, so it cannot run without the teacher")
    return out


def hf_set(snapshot):
    sys.path.insert(0, str(HERE))
    import snapshots as S
    repo, rev, _, _ = S.PINS[snapshot]
    d = f"{repo.split('/')[-1]}@{rev}"
    return {"name": f"gm730-hf-{snapshot}", "env": "GM730_HF", "local_root": local("gm730", "GM730_DATA", "hf"), "include": [f"{d}/*"]}


def data_sets(job, route, teacher=True, init_root=None):
    """The `[[data]]` entries a job reads; `init_root` is what the fine-tune starts from: the
    onnx-fp32 directory (rr-qat, $GM730_INIT) or the weights directory (cre-qat, $GM737_INIT)."""
    windows = {"name": "gm730-windows", "env": "GM730_WINDOWS", "local_root": local("gm730", "GM730_DATA", "windows"),
               "include": ["train/*", "dev/*"]}
    out = [windows]
    if job == "rr-teacher":
        out += [{"name": "gm730-ct-pairs", "env": "GM730_CT", "local_root": local("gm730", "GM730_DATA", "ct"), "include": ["*"]},
                hf_set(SNAPSHOT["rr-teacher"])]
        return out
    if route in ("jina", "gte", "jabs") + CRE_ROUTES:
        out.append({"name": "gm456-v0.4-full-gm730", "env": "GM456_DATA", "local_root": local("gm456", "GM456_DATA"),
                    "include": ["v0.4-full/queries.jsonl", "v0.4-full/manifest.json", "v0.4-full/targets.jsonl"]})
    if route == "jabs":
        out.append(gm738_absent())
    elif route in ("cre2", "cre3"):
        out.append(gm761_names())
    elif teacher and route not in NO_TEACHER_ROUTES:
        out.append({"name": "gm730-teacher", "env": "GM730_TEACHER", "local_root": local("gm730", "GM730_DATA", "teacher"), "include": ["*"]})
    out.append(hf_set(SNAPSHOT[route]))
    if init_root is not None and route in CRE_ROUTES:
        out.append({"name": CRE_INIT[route][0], "env": CRE_INIT[route][1], "local_root": init_root,
                    "include": ["model.safetensors"]})
    elif init_root is not None:
        out.append({"name": "gm730-rr-final-onnx-fp32", "env": "GM730_INIT", "local_root": init_root,
                    "include": ["model.onnx"]})
    return out


def q(s):
    return json.dumps(s)


TASK = {"gm730": "GM-730", "gm738": "GM-738", "gm737": "GM-737", "gm761": "GM-761"}
# cre-qat start per route: (data set name, env var of its local copy on the instance)
CRE_INIT = {"cre": ("gm737-cre-final-weights", "GM737_INIT"), "cre2": ("gm761-cre2-final-weights", "GM761_INIT"),
            "cre3": ("gm761-cre3-final-weights", "GM761_INIT")}


def prefix(job):
    """The ledger prefix of a job's name and file: gm738 for route jabs, gm737 for route cre,
    gm761 for routes cre2 and cre3, else gm730."""
    if job.startswith("jabs-"):
        return "gm738"
    if job.startswith(("cre2-", "cre3-")):
        return "gm761"
    return "gm737" if job.startswith("cre-") else "gm730"


def job_name(job, teacher=True, family=DEFAULT_FAMILY):
    name = job if teacher else job + NO_TEACHER_SUFFIX
    return name if family == DEFAULT_FAMILY else f"{name}-{family}"


def scaled(minutes, family):
    """`minutes` on g5 scaled to the family, rounded up to whole minutes."""
    # round() first, so a product that is whole up to float noise is not rounded up a minute
    return math.ceil(round(minutes * FAMILIES[family]["time_factor"], 6))


def with_job_args(job, steps, family=DEFAULT_FAMILY):
    """Each step's args plus --job-steps (this step and the ones after it) and the job's
    --eta-limit-minutes."""
    n, eta = len(steps), scaled(ETA_LIMIT_MINUTES[job], family)
    return [(name, entry, list(args) + ["--job-steps", str(n - i), "--eta-limit-minutes", str(eta)])
            for i, (name, entry, args) in enumerate(steps)]


def render(job, header, steps, data, teacher=True, family=DEFAULT_FAMILY):
    """GM-457 job TOML text; `job` is the section 5 key (rr-grid, ...)."""
    types = FAMILIES[family]["instance_types"]
    if types:
        header = header + [f"On {family} ({', '.join(types)}): max_minutes and --eta-limit-minutes are the g5",
                           f"values x {FAMILIES[family]['time_factor']}, rounded up."]
    lines = [f"# {line}" if line else "#" for line in header] + [
        f"name = {q(prefix(job) + '-' + job_name(job, teacher, family))}",
        f"requirements = {q(REQUIREMENTS)}",
        "smoke = true",
        f"max_minutes = {scaled(MAX_MINUTES[job], family)}",
        'max_minutes_scope = "job"',
        f"checkpoint_minutes = {CHECKPOINT_MINUTES}",
        f"grace_seconds = {GRACE_SECONDS}",
        f"max_attempts = {MAX_ATTEMPTS}",
    ]
    if types:
        lines.append("instance_types = [" + ", ".join(q(t) for t in types) + "]")
    for name, entry, args in with_job_args(job, steps, family):
        lines += ["", "[[steps]]", f"name = {q(name)}", f"entry = {q(entry)}",
                  "args = [" + ", ".join(q(a) for a in args) + "]", 'device = "cuda"']
    for ds in data:
        lines += ["", "[[data]]", f"name = {q(ds['name'])}", f"env = {q(ds['env'])}", f"local_root = {q(ds['local_root'])}",
                  "include = [" + ", ".join(q(i) for i in ds["include"]) + "]"]
    return "\n".join(lines) + "\n"


def teacher_job(family=DEFAULT_FAMILY):
    steps = [("teacher", f"{REL}/score_teacher.py", ["--seed", SEED])]
    return render("rr-teacher", ["GM-730 job RR-T: gte-mb fp32 logits for every train and dev window pair,",
                                 "plus the C-T parity pairs (written by make_jobs.py)."],
                  steps, data_sets("rr-teacher", "rr"), family=family)


def grid_job(route, teacher=True, family=DEFAULT_FAMILY):
    steps = [(name, ENTRY[route], ["--stage", "grid"] + COMMON[route] + args) for name, args in grid(route, teacher)]
    hdr = [f"{TASK[prefix(route + '-')]} job {route}-grid: the pre-registered dev grid, one step per config",
           ("(alpha 0, no teacher; written by make_jobs.py)." if route in NO_TEACHER_ROUTES else
            f"({'with' if teacher else 'without'} the RR-T teacher; written by make_jobs.py).")]
    return render(f"{route}-grid", hdr, steps, data_sets(f"{route}-grid", route, teacher), teacher, family)


def final_job(route, final_configs, teacher=True, family=DEFAULT_FAMILY):
    import hashlib
    final_configs = Path(final_configs)
    sidecar = final_configs.with_suffix(".sha256")
    sha = hashlib.sha256(final_configs.read_bytes()).hexdigest()
    if not sidecar.exists() or sidecar.read_text().split()[0] != sha:
        raise SystemExit(f"{final_configs}: sha256 {sha} is not the one freeze.py wrote to {sidecar}")
    fc = json.loads(final_configs.read_text())
    if route not in fc:
        raise SystemExit(f"{final_configs}: no frozen config for route {route}; run freeze.py first")
    entry = fc[route]
    if not entry.get("s4", {}).get("pass"):
        raise SystemExit(f"{final_configs}: route {route} failed its S4 dev gate; no final job")
    if not entry.get("s1", {"pass": True}).get("pass"):
        raise SystemExit(f"{final_configs}: route {route} failed its S1 replica check; no final job")
    args = list(entry["args"])
    if route in CRE_ROUTES:
        args += ["--export-minutes", str(CRE_FINAL_EXPORT_MINUTES)]
    steps = [("final", ENTRY[route], ["--stage", "final"] + COMMON[route] + args),
             ("shuffled", ENTRY[route], ["--stage", "final", "--control", CONTROL[route]] + COMMON[route] + args)]
    hdr = [f"{TASK[prefix(route + '-')]} job {route}-final: frozen config {entry['name']} and its {CONTROL[route]} control,",
           "each exported, quantised and parity-checked at the end of its step",
           f"(final_configs.json sha256 {sha}; written by make_jobs.py)."]
    return render(f"{route}-final", hdr, steps, data_sets(f"{route}-final", route, teacher), teacher, family)


QAT = ["--steps", "400", "--eval-every", "100", "--lr", "1e-5", "--tau-t", "1", "--alpha", "0.5", "--batch", "32",
       "--max-len", "256", "--micro-queries", "4", "--micro-batch", "128", "--cp2-safety", "0.005", "--seed", SEED]


def qat_job(init_run, family=DEFAULT_FAMILY):
    """rr-qat: one step `qat` from <init_run>/out/final (a pulled rr-final run): its
    train.json bestParamsSha256 pins the start, and its onnx-fp32/model.onnx must be the
    file export.json recorded, holding parameters that hash to it (as train_ce.py
    --init-params-sha256 checks on the instance)."""
    import hashlib
    final = Path(init_run).expanduser() / "out" / "final"
    onnx_dir = final / "onnx-fp32"
    for f in (final / "train.json", final / "export.json", onnx_dir / "model.onnx"):
        if not f.exists():
            raise SystemExit(f"{f}: missing; --init-run must be a pulled rr-final run")
    want = json.loads((final / "train.json").read_text()).get("bestParamsSha256")
    if not want:
        raise SystemExit(f"{final / 'train.json'}: no bestParamsSha256")
    recorded = json.loads((final / "export.json").read_text())["fp32"]["files"]["model.onnx"]
    h = hashlib.sha256()
    with open(onnx_dir / "model.onnx", "rb") as fh:
        for chunk in iter(lambda: fh.read(1 << 20), b""):
            h.update(chunk)
    if h.hexdigest() != recorded:
        raise SystemExit(f"{onnx_dir / 'model.onnx'}: sha256 {h.hexdigest()} != export.json's {recorded}")
    sys.path.insert(0, str(HERE))
    import torch
    import train_ce as TC
    got = TC.L.params_sha256(TC.L.onnx_params(TC.load_model(torch.device("cpu")), onnx_dir / "model.onnx"))
    if got != want:
        raise SystemExit(f"{onnx_dir / 'model.onnx'}: parameters sha256 {got} != train.json bestParamsSha256 {want}")
    steps = [("qat", ENTRY["rr"], ["--stage", "qat", "--init-onnx", "$GM730_INIT/model.onnx",
                                   "--init-params-sha256", want] + QAT)]
    hdr = ["GM-734 job rr-qat: quantization-aware fine-tune of the RR final model, exported,",
           "quantised and parity-checked (C-P, C-P2) at the end of its step",
           f"(start: {Path(init_run).name}, params sha256 {want}; written by make_jobs.py)."]
    return render("rr-qat", hdr, steps, data_sets("rr-qat", "rr", True, gmesh_data.collapse(onnx_dir)), True, family)


def sha256_path(path):
    import hashlib
    h = hashlib.sha256()
    with open(path, "rb") as fh:
        for chunk in iter(lambda: fh.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def cre_qat_job(init_run, steps=CRE_QAT_STEPS, family=DEFAULT_FAMILY, route="cre"):
    """cre-qat (cre2-qat): one step `qat` from <init_run>/out/final/weights/model.safetensors (a
    pulled gm737-cre-final or gm761-cre2-final run). The file's parameters must hash
    (trainlib.params_sha256) to its train.json bestParamsSha256, or for a LoRA final (config
    mode "lora", whose best params are the adapters) to export.weights.paramsSha256, the merged
    model it saved; that hash is passed as --init-sha256, which the trainer checks again on the
    instance."""
    run_kind = f"{prefix(route + '-')}-{route}-final"
    final = Path(init_run).expanduser() / "out" / "final"
    weights = final / "weights" / "model.safetensors"
    for f in (final / "train.json", weights):
        if not f.exists():
            raise SystemExit(f"{f}: missing; --init-run must be a pulled {run_kind} run")
    tj = json.loads((final / "train.json").read_text())
    lora = (tj.get("config") or {}).get("mode") == "lora"
    field = "export.weights.paramsSha256" if lora else "bestParamsSha256"
    want = ((tj.get("export") or {}).get("weights") or {}).get("paramsSha256") if lora else tj.get("bestParamsSha256")
    if not want:
        raise SystemExit(f"{final / 'train.json'}: no {field}")
    if int(steps) <= 0:
        raise SystemExit(f"--steps {steps}: must be positive")
    sys.path.insert(0, str(HERE))
    import trainlib as L
    from safetensors.torch import load_file
    got = L.params_sha256(load_file(str(weights)))
    if got != want:
        raise SystemExit(f"{weights}: parameters sha256 {got} != train.json {field} {want}")
    steps_ = [("qat", ENTRY[route], ["--model", "cre", "--stage", "qat",
                                     "--init-weights", f"${CRE_INIT[route][1]}/model.safetensors",
                                     "--init-sha256", want, "--steps", str(int(steps))] + CRE_QAT)]
    hdr = [f"{TASK[prefix(route + '-')]} job {route}-qat: quantization-aware self-distillation of the CRE final model (fp32),",
           "exported fp32 at the end of its step; int8 is quantised on the laptop (Q3)",
           f"(start: {Path(init_run).name}, params sha256 {want}, file sha256 {sha256_path(weights)};",
           "written by make_jobs.py)."]
    return render(f"{route}-qat", hdr, steps_,
                  data_sets(f"{route}-qat", route, False, gmesh_data.collapse(weights.parent)), True, family)


def require_s0(path):
    """S0 (GM-738 section 3): route jabs writes no job without a passing s0.json."""
    if path is None:
        raise SystemExit("STOP S0: route jabs needs --s0 <s0.json> (run_measure.sh jobs --m2 K/N writes it)")
    try:
        s0 = json.loads(Path(path).read_text())
    except (OSError, ValueError) as e:
        raise SystemExit(f"STOP S0: {path}: {e}")
    if s0.get("pass") is not True:
        raise SystemExit(f"STOP S0: {path} does not pass (point {s0.get('point')}, Wilson upper "
                         f"{s0.get('wilsonUpper')}); no route jabs job")


def write(job, text, out_dir):
    """Write the TOML and check it loads as a GM-457 job."""
    out_dir = Path(out_dir)
    out_dir.mkdir(parents=True, exist_ok=True)
    path = out_dir / f"{prefix(job)}-{job}.toml"
    path.write_text(text)
    sys.path.insert(0, str(REPO / "eval" / "gpu"))
    import gpu_train
    j = gpu_train.load_job(path)
    print(f"{path}: {len(j['steps'])} steps, {len(j['data'])} data sets, max_minutes {j['max_minutes']}")
    for ds in j["data"]:
        if not gmesh_data.expand(ds["local_root"]).is_dir():
            print(f"warning: {ds['name']}: local_root {ds['local_root']} is not a directory here", file=sys.stderr)
    return path


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    sub = ap.add_subparsers(dest="cmd", required=True)
    t = sub.add_parser("teacher")
    g = sub.add_parser("grid")
    f = sub.add_parser("final")
    qa = sub.add_parser("qat")
    qa.add_argument("--init-run", required=True, type=Path,
                    help="the pulled rr-final (gm737-cre-final, gm761-cre2-final) run dir")
    qa.add_argument("--route", choices=("rr",) + CRE_ROUTES, default="rr")
    qa.add_argument("--steps", type=int, default=CRE_QAT_STEPS, help="route cre: QAT optimizer steps")
    for p in (g, f):
        p.add_argument("--route", required=True, choices=ALL_ROUTES)
        p.add_argument("--no-teacher", action="store_true")
        p.add_argument("--s0", type=Path, help="route jabs: the passing S0 sample check (s0.json)")
    f.add_argument("--final", required=True, type=Path)
    for p in (t, g, f, qa):
        p.add_argument("--family", choices=tuple(FAMILIES), default=DEFAULT_FAMILY)
        p.add_argument("--out-dir", type=Path, default=JOBS)
    a = ap.parse_args(argv)
    if a.cmd in ("grid", "final") and a.route == "jabs":
        require_s0(a.s0)
    if a.cmd == "teacher":
        write(job_name("rr-teacher", True, a.family), teacher_job(a.family), a.out_dir)
    elif a.cmd == "qat" and a.route in CRE_ROUTES:
        write(job_name(f"{a.route}-qat", True, a.family), cre_qat_job(a.init_run, a.steps, a.family, a.route),
              a.out_dir)
    elif a.cmd == "qat":
        write(job_name("rr-qat", True, a.family), qat_job(a.init_run, a.family), a.out_dir)
    elif a.cmd == "grid":
        write(job_name(f"{a.route}-grid", not a.no_teacher, a.family), grid_job(a.route, not a.no_teacher, a.family),
              a.out_dir)
    else:
        write(job_name(f"{a.route}-final", not a.no_teacher, a.family),
              final_job(a.route, a.final, not a.no_teacher, a.family), a.out_dir)
    return 0


if __name__ == "__main__":
    sys.exit(main())
