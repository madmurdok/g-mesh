#!/usr/bin/env bash
# GM-737 laptop side (docs/design/GM-737-cre-finetune.md, sections 4-6): one fail-fast
# background script per call. Run it with bash (not zsh):
#
#   bash eval/training/gm737/run_measure.sh --dry
#   bash eval/training/gm737/run_measure.sh pre
#   bash eval/training/gm737/run_measure.sh freeze --run <pulled gm737-cre-grid run dir>
#   bash eval/training/gm737/run_measure.sh quant --run <pulled gm737-cre-final run dir> [--qat-steps N]
#   bash eval/training/gm737/run_measure.sh quant --run <final run> --qat-run <pulled gm737-cre-qat run dir>
#   bash eval/training/gm737/run_measure.sh eval --run <pulled gm737-cre-final run dir>
#
# --dry: the CPU smoke. The cre grid TOMLs for every GPU family, budget-checked and
#   installed into $OUT/jobs-installed; train_encoder.py --model cre on a tiny subset
#   (grid, then final: export, C-P, Q0); freeze.py --route cre on a fake run made of the
#   smoke result (S4 may pass or STOP on 16 dev queries); recipe.py --sweep 0.7 --limit 8 on the smoke
#   export (M9); go_rule.py on GM-736's stored CRE base int8 reports (expected NO-GO).
# pre: S0 (no spend on failure). snapshots.py verify cre; C-R1 (the training-side load of
#   the pinned CRE vs the GM-703 fp32 ONNX: CLS cosine distance <= 1e-4 on 1,000 dev node
#   texts and the 20 prefixed queries of the parity sample); C-0 (laptop ORT dev MRR of the
#   unmodified CRE) and the base int8 (GM-736 s7) dev MRR, kept for S1 and C-P2; C-R2 (our
#   cre export of the unmodified model, R1 at alpha 0.7 s7, gate median within 0.001 of
#   GM-736's 0.9957). Writes $OUT/s0.json; then the committed grid TOMLs must equal the
#   generated ones, and budget.py (S3) admits at least one family's (each refused one is named).
# freeze: freeze.py --route cre --base-mrr <C-0> (S1, S4; a STOP ends the step with no final
#   TOML), then the final TOMLs for every family: staged, each budget-checked; the admitted ones
#   are copied into eval/gpu/jobs, a refused one is removed from there (none admitted -> FAILED).
# quant: stage Q, section 5. C-P of both steps (instance); Q1 R1 sweep 0.3-0.7, export at the
#   best alpha, gate on the frozen parity sample, laptop C-P2; only if Q1 missed: Q1b (best
#   alpha 0.7: sweep 0.8, 0.9; export and gate again only on a new best alpha), then Q2 (R2
#   sensitivity + greedy at the best alpha, export, gate, C-P2); only if Q2 missed: the
#   cre-qat TOMLs (make_jobs.py qat --route cre, --steps $QAT_STEPS when set) staged, each
#   budget-checked, the admitted ones installed (D4 a: launched by rule). With --qat-run: Q3 quantises the QAT'd fp32 (R1 sweep and
#   plain s7, both measured against the fine-tuned fp32 of --run), exports the one with the
#   higher selection median, gates it and runs C-P2 against the fine-tuned fp32; Q4 STOP on a
#   miss. On a pass the shuffled control is quantised with the same recipe (alpha or plain) and
#   exclusions (no selection).
#   Writes $OUT/quant/recipe.json.
# eval: stage B, section 6. S5 dev of the shuffled control, the arms (candidate int8 with its
#   words-shuffled row, shuffled int8, candidate fp32) registered and run on v2, check-run,
#   C-S on v2 (eval_checks cs vs the CRE base int8), P3 of the candidate, the reports G-A (vs
#   jina int8), G-B (vs J), C-S and the informational one (vs the CRE base int8), the cost pass
#   (measure_costs.sh, candidate vs jina int8), the GM-434 table set, go_rule.py.
# Before each GPU job: python eval/training/gm730/budget.py check --job <toml> (the ledger
# moves with every run).
#
# Writes $OUT/progress.log and $OUT/summary.txt (one line per stage; FAILED on the first
# error). Environment: PY (the gm730 venv python), PYQ (recipe.py and parity.py; default the
# GM-703 venv), GMESH_BIN (default <worktree>/target/release/g-mesh, built with --features
# embed-eval), GMESH_DATA, GM737_DATA, GM730_DATA, GM456_DATA, GM703_DATA, GM736_DATA,
# EVAL_DATA, GM737_OUT, THREADS, QAT_STEPS, GM737_NO_QAT (set: a Q1-Q2 miss stops quant with exit 3
# instead of staging QAT TOMLs; its value names the run in the summary), CRE_ROUTE (default cre: the route of pre's grid
# TOMLs and of quant's QAT TOMLs; gm761/run_measure.sh runs pre and quant with cre2).

# shellcheck disable=SC2086 # arm and corpus lists are space-separated strings
set -Eeuo pipefail

if [ -z "${GM737_CAFFEINATED:-}" ]; then
    GM737_CAFFEINATED=1 exec caffeinate -i -s bash "$0" "$@"
fi

CMD="${1:-}"; shift || true
RUN=""; QAT_RUN=""; QAT_STEPS="${QAT_STEPS:-}"
while [ $# -gt 0 ]; do
    case "$1" in
        --run) RUN="$2"; shift ;;
        --qat-run) QAT_RUN="$2"; shift ;;
        --qat-steps) QAT_STEPS="$2"; shift ;;
        *) echo "unknown argument $1" >&2; exit 2 ;;
    esac
    shift
done

HERE="$(cd "$(dirname "$0")" && pwd)"
REPO="$(cd "$HERE/../../.." && pwd)"
G730="$REPO/eval/training/gm730"
EMB="$REPO/eval/embedding"
GMESH_DATA="${GMESH_DATA:-$HOME/Projects/ClaudeProjects/.data/g-mesh/g-mesh-data}"  # the data root; default as in eval/gmesh_data.py
GMESH_DATA="${GMESH_DATA/#\~/$HOME}"  # a leading ~ expands as in Python
GM737_DATA="${GM737_DATA:-$GMESH_DATA/gm737}"
GM730_DATA="${GM730_DATA:-$GMESH_DATA/gm730}"
GM456_DATA="${GM456_DATA:-$GMESH_DATA/gm456}"
GM703_DATA="${GM703_DATA:-$GMESH_DATA/gm703}"
GM736_DATA="${GM736_DATA:-$GMESH_DATA/gm736}"
EVAL_DATA="${EVAL_DATA:-${GMESH_EVAL_DATA:-$HOME/Projects/ClaudeProjects/.data/g-mesh/g-mesh-eval-data}/v2}"  # default as in eval/gmesh_data.py
EVAL_DATA="${EVAL_DATA/#\~/$HOME}"  # a leading ~ expands as in Python
PY="${PY:-$GM730_DATA/venv-probe/bin/python}"
PYQ="${PYQ:-$GM703_DATA/venv/bin/python}"
BIN="${GMESH_BIN:-$REPO/target/release/g-mesh}"
THREADS="${THREADS:-4}"
V2="$EMB/v2"
V2_RUNS="$EVAL_DATA/work/runs"
V2_CORPORA="excalidraw g-mesh gin py-requests ripgrep task-tracker-mcp"
INT8=jina-v2-base-code-int8-structured
J_ARM=gm730-jina-full-int8-structured
CRE_BASE=coderankembed-int8sq-structured
CAND=gm737-cre-full-int8sq-structured
SHUF=gm737-cre-shuf-int8sq-structured
FP32_ARM=gm737-cre-full-fp32-structured
CRE_FP32_ONNX="$GM703_DATA/models/coderankembed-fp32"   # the GM-703 export of the unmodified CRE
CRE_BASE_INT8="$GM736_DATA/models/coderankembed-int8-sq-s7"  # GM-736 R1 (alpha 0.7, s7)
JINA_FP32="${JINA_FP32:-$EVAL_DATA/stored/models/jina-v2-base-code-fp32-r}"
JINA_INT8="${JINA_INT8:-$EVAL_DATA/stored/models/jina-v2-base-code-int8}"
GM736_GATE_MEDIAN=0.9957   # GM-736 R1 s7 gate median on the frozen parity sample (results doc section 1)
CR2_TOL=0.001
CR1_MAX_COS_DIST=1e-4
CR1_TEXTS=1000
Q1_ALPHAS=0.3,0.4,0.5,0.6,0.7
Q1B_ALPHAS=0.8,0.9
EDGE_ALPHA=0.7
FINAL="$GM737_DATA/final_configs.json"
CRE_ROUTE="${CRE_ROUTE:-cre}"
JOBS="$REPO/eval/gpu/jobs"
FAMILIES="$("$PY" -c 'import sys; sys.path.insert(0, sys.argv[1]); import make_jobs; print(" ".join(make_jobs.FAMILIES))' "$G730")"
case "$CMD" in
    --dry) OUT="${GM737_OUT:-$GM737_DATA/dry}" ;;
    pre|freeze|quant|eval) OUT="${GM737_OUT:-$GM737_DATA/measure}" ;;
    *) echo "usage: run_measure.sh --dry | pre | freeze --run DIR | quant --run DIR [--qat-steps N] [--qat-run DIR] | eval --run DIR" >&2; exit 2 ;;
esac
case "$CMD" in
    freeze|quant|eval) [ -n "$RUN" ] || { echo "$CMD needs --run <pulled run dir>" >&2; exit 2; } ;;
esac
mkdir -p "$OUT"
PROGRESS="$OUT/progress.log"
SUMMARY="$OUT/summary.txt"
export GMESH_DATA GM737_DATA GM730_DATA GM456_DATA GM703_DATA GM736_DATA GM730_PROGRESS="$PROGRESS"
export HF_HUB_OFFLINE=1 TOKENIZERS_PARALLELISM=false
STAGE="start"

log() { echo "$(date +%H:%M:%S) $*" >> "$PROGRESS"; }
summary() { echo "$*" >> "$SUMMARY"; log "summary: $*"; }
trap 'summary "FAILED at stage $STAGE (exit $?)"' ERR
stage() { STAGE="$1"; log "stage $STAGE"; }
jget() { "$PY" -c 'import json,sys; d=json.load(open(sys.argv[1]))
for k in sys.argv[2].split("."): d=d[k]
print(d)' "$1" "$2"; }
timed() {  # timed <log> <cmd...>: run, append /usr/bin/time -p to the log; rc kept
    local lg="$1"; shift
    local rc=0
    /usr/bin/time -p "$@" >> "$lg" 2>&1 || rc=$?
    return $rc
}
times_of() { grep -E '^(real|user|sys) ' "$1" | tail -3 | tr '\n' ' '; }
# budget_each <out dir> <toml>...: S3 budget check of each TOML (the family it launches on, at
# the ledger's current spend); writes <out dir>/budget-<toml name>.txt and sets BUDGET_OK and
# BUDGET_REFUSED to the passing and refused TOML names. Returns 1 when none passes.
budget_each() {
    local dir="$1" f n rc; shift
    BUDGET_OK=""; BUDGET_REFUSED=""
    for f in "$@"; do
        n="$(basename "$f")"; rc=0
        "$PY" "$G730/budget.py" check --job "$f" > "$dir/budget-$n.txt" 2>&1 || rc=$?
        if [ "$rc" = 0 ]; then BUDGET_OK="$BUDGET_OK $n"; else BUDGET_REFUSED="$BUDGET_REFUSED $n(rc=$rc)"; fi
        log "budget $n exit $rc: $(tr '\n' ';' < "$dir/budget-$n.txt")"
    done
    [ -n "$BUDGET_OK" ]
}
# install_jobs <staged dir> <log>: S3 budget check of every staged TOML; only the admitted ones
# are copied into $JOBS, and a refused one is removed from $JOBS, so no TOML there would breach
# the cap at the current spend. None admitted -> FAILED with nothing installed.
install_jobs() {
    local stg="$1" lg="$2" n
    if ! budget_each "$stg" "$stg"/*.toml; then
        summary "budget of every staged TOML REFUSED:$BUDGET_REFUSED; no TOML installed (see $stg/budget-*.txt)"
        false
    fi
    mkdir -p "$JOBS"
    for n in $BUDGET_OK; do cp "$stg/$n" "$JOBS/$n"; done
    for n in $BUDGET_REFUSED; do rm -f "$JOBS/${n%%(*}"; done
    echo "installed$BUDGET_OK into $JOBS; refused:${BUDGET_REFUSED:- none}" >> "$lg"
    summary "budget: installed$BUDGET_OK; refused (not installed, do not launch):${BUDGET_REFUSED:- none}"
}
# devmrr <out.json> <onnx>...: laptop ORT dev MRR of each ONNX the way train_encoder.py
# --model cre evaluates it (CLS, query prefix); DEV_ARGS narrows the dev set (smoke only)
devmrr() {
    local out="$1"; shift
    "$PY" - "$G730" "$OUT/devmrr-args" "$out" "${DEV_ARGS:-}" "$@" <<'PYEOF'
import json, sys
from pathlib import Path
sys.path.insert(0, sys.argv[1])
import train_encoder as TE
import trainlib as L
a = TE.parse(["--model", "cre", "--stage", "final", "--lr", "1e-5", "--out", sys.argv[2]] + sys.argv[4].split())
data = TE.Data(a)
snap = L.S.path_of(TE.MODELS["cre"][1])
toks = (L.tokenizer(snap, a.max_len_query), L.tokenizer(snap, a.max_len_doc))
res = {p: L.summarize(TE.ort_dev_eval(Path(p), toks, data, a))["mrr"] for p in sys.argv[5:]}
res["devQueries"] = len(data.dev_q)
Path(sys.argv[3]).write_text(json.dumps(res, indent=1) + "\n")
print(json.dumps(res))
PYEOF
}
# cp2 <label> <fp32 onnx> <int8 onnx>: laptop C-P2: int8 dev MRR >= fp32 dev MRR - (the base
# CRE's own R1 gap from s0.json + 0.01); writes $Q/cp2-<label>.json; returns 3 on a miss
cp2() {
    local label="$1" fp32="$2" int8="$3"
    devmrr "$Q/devmrr-$label.json" "$fp32" "$int8" >> "$Q/quant.log" 2>&1 || return $?
    "$PY" - "$Q/devmrr-$label.json" "$OUT/s0.json" "$fp32" "$int8" "$Q/cp2-$label.json" <<'PYEOF'
import json, sys
d, s0 = json.load(open(sys.argv[1])), json.load(open(sys.argv[2]))
fp32, int8 = d[sys.argv[3]], d[sys.argv[4]]
gap = s0["c0"]["mrr"] - s0["baseInt8"]["mrr"]
floor = fp32 - (gap + 0.01)
r = {"check": "C-P2 (laptop)", "int8DevMrr": int8, "fp32DevMrr": fp32, "baseGap": gap, "margin": 0.01,
     "floor": floor, "pass": int8 >= floor}
json.dump(r, open(sys.argv[5], "w"), indent=1)
print(json.dumps(r))
sys.exit(0 if r["pass"] else 3)
PYEOF
}
# recipe <models dir> <fp32 dir> <args...>: gm736/recipe.py --weights s7 on a GM-737 export
recipe() {
    local models="$1" fp32="$2"; shift 2
    "$PYQ" -I "$EMB/gm736/recipe.py" --weights s7 --fp32-dir "$fp32" --models "$models" --work "$Q/work" \
        --jina-fp32 "$JINA_FP32" --jina-int8 "$JINA_INT8" "$@"
}
# best_of <sweep json>: "<best alpha> <its selection median>"
best_of() {
    "$PY" -c 'import json,sys; d=json.load(open(sys.argv[1])); a=d["best_alpha"]
print(a, next(r["median"] for r in d["rows"] if r["alpha"] == a))' "$1"
}
# try_gate <step> <models dir> <fp32 dir> <alpha|plain> [exclude file] [reference fp32 dir]:
# export (<alpha> R1 smoothing, or `plain`: the s7 recipe without smoothing) from <fp32 dir>,
# gate and C-P2 against the reference fp32 (the fine-tuned one: <fp32 dir> unless given);
# returns 0 when both pass, 3 on a miss; records $Q/<step>-gate.json and $Q/cp2-<step>.json.
# Called in an `||` list, where set -e is off, so every command's status is returned explicitly.
try_gate() {
    local step="$1" models="$2" fp32="$3" alpha="$4" excl="${5:-}" ref="${6:-$3}" rc=0 how
    if [ "$alpha" = plain ]; then how=(--plain); else how=(--alpha "$alpha"); fi
    recipe "$models" "$fp32" --ref-fp32-dir "$ref" --export "${how[@]}" ${excl:+--exclude-file "$excl"} >> "$Q/quant.log" 2>&1 || return $?
    recipe "$models" "$fp32" --ref-fp32-dir "$ref" --gate >> "$Q/quant.log" 2>&1 || rc=$?
    [ "$rc" = 0 ] || [ "$rc" = 3 ] || return "$rc"
    cp "$Q/work/gate-s7.json" "$Q/$step-gate.json" || return $?
    local crc=0
    cp2 "$step" "$ref/model.onnx" "$models/coderankembed-int8-sq-s7/model.onnx" || crc=$?
    [ "$crc" = 0 ] || [ "$crc" = 3 ] || return "$crc"
    summary "$step: $( [ "$alpha" = plain ] && echo 'plain s7' || echo "alpha $alpha")${excl:+, exclusions $excl}; reference $ref; gate $( [ "$rc" = 0 ] && echo pass || echo MISS ) (median $(jget "$Q/$step-gate.json" Q-D.coderankembed.median), p1 $(jget "$Q/$step-gate.json" Q-D.coderankembed.p1), $(jget "$Q/$step-gate.json" size.bytes) B); C-P2 $( [ "$crc" = 0 ] && echo pass || echo MISS ) (int8 $(jget "$Q/cp2-$step.json" int8DevMrr) >= floor $(jget "$Q/cp2-$step.json" floor))"
    [ "$rc" = 0 ] && [ "$crc" = 0 ] && return 0
    return 3
}
# passed <step> <models dir> <alpha|plain> [exclude file]: writes $Q/recipe.json for the passing
# step (alpha null for plain s7)
passed() {
    "$PY" - "$Q/recipe.json" "$1" "$2/coderankembed-int8-sq-s7" "$3" "${4:-}" <<'PYEOF'
import json, sys
plain = sys.argv[4] == "plain"
json.dump({"step": sys.argv[2], "modelDir": sys.argv[3], "recipe": "plain s7" if plain else "R1 s7",
           "alpha": None if plain else float(sys.argv[4]), "excludeFile": sys.argv[5] or None},
          open(sys.argv[1], "w"), indent=1)
PYEOF
    summary "quant: $1 passes; recipe $(tr -d '\n ' < "$Q/recipe.json")"
}

summary "GM-737 $CMD $(date '+%F %T'); uptime: $(uptime | sed 's/.*load/load/')"
"$PY" -c 'import torch, transformers, numpy; assert torch.__version__.startswith("2.2.2") and transformers.__version__ == "4.48.3" and numpy.__version__ == "1.26.4"'
# einops: CodeRankEmbed's remote code imports it; requirements.txt pins it
"$PY" - "$G730/requirements.txt" <<'PYEOF' || { summary "STOP: $PY lacks the pinned einops (uv pip install --python $PY --require-hashes --no-deps -r <the einops lines of $G730/requirements.txt>)"; false; }
import re, sys
want = re.search(r"^einops==(\S+)", open(sys.argv[1]).read(), re.M).group(1)
import einops
assert einops.__version__ == want, f"einops {einops.__version__} != pinned {want}"
PYEOF

# ---------------------------------------------------------------------------- dry
if [ "$CMD" = "--dry" ]; then
    S="$OUT"
    rm -rf "$S"/cre-* "$S"/jobs* "$S/fake-run" "$S/q"
    L="$S/dry.log"; : > "$L"
    stage "jobs"
    for fam in $FAMILIES; do "$PY" "$G730/make_jobs.py" grid --route cre --family "$fam" --out-dir "$S/jobs" >> "$L" 2>&1; done
    JOBS="$S/jobs-installed" install_jobs "$S/jobs" "$L"

    stage "train"
    ENC=(--model cre --epochs 1 --batch 8 --resamples 1000 --train-repos zustand --max-train-queries 24
         --dev-repos ky --max-dev-queries 16 --docs-per-query 4 --mode full --lr 1e-5 --tau 0.05 --alpha 0
         --grad-checkpoint --threads "$THREADS")
    timed "$L" "$PY" "$G730/train_encoder.py" "${ENC[@]}" --stage grid --out "$S/cre-grid"
    summary "train grid: $("$PY" -c 'import json,sys; t=json.load(open(sys.argv[1])); print([(h["epoch"], round(h["mrr"],4)) for h in t["history"]])' "$S/cre-grid/train.json"); $(times_of "$L")"
    timed "$L" "$PY" "$G730/train_encoder.py" "${ENC[@]}" --stage final --out "$S/cre-final"
    summary "train final: export.json $(tr -d '\n ' < "$S/cre-final/export.json" | cut -c1-400); $(times_of "$L")"

    stage "freeze"
    "$PY" - "$G730" "$S/cre-grid" "$S/fake-run" <<'PYEOF'
import json, shutil, sys
from pathlib import Path
sys.path.insert(0, sys.argv[1])
import make_jobs as MJ
for name, args in MJ.grid("cre"):
    d = Path(sys.argv[3]) / "out" / name
    d.mkdir(parents=True, exist_ok=True)
    r = json.loads((Path(sys.argv[2]) / "result.json").read_text())
    (d / "result.json").write_text(json.dumps(dict(r, name=name, args=args)))
PYEOF
    base="$(jget "$S/cre-grid/result.json" base.mrr)"
    rc=0; "$PY" "$G730/freeze.py" --route cre --run "$S/fake-run" --final "$S/jobs/final_configs.json" --base-mrr "$base" \
        > "$S/freeze.txt" 2>&1 || rc=$?
    # the smoke's 16 dev queries can land either side of S4's 0.5448: a pass (0) or a STOP (2)
    [ "$rc" = 0 ] || [ "$rc" = 2 ] || { summary "freeze cre exit $rc (0 or 2 expected on the smoke): $(tr '\n' ' ' < "$S/freeze.txt")"; false; }
    summary "freeze (smoke results): exit $rc ($( [ "$rc" = 0 ] && echo 'S4 pass' || echo 'S4/S1 STOP')); $(tr '\n' ';' < "$S/freeze.txt")"

    stage "quant (M9)"
    Q="$S/q"; mkdir -p "$Q/work"
    recipe "$Q/models" "$S/cre-final/onnx-fp32" --sweep "$EDGE_ALPHA" --limit 8 >> "$L" 2>&1
    summary "recipe.py --sweep $EDGE_ALPHA --limit 8 on the smoke export: $(best_of "$Q/work/sweep-s7-limit8.json")"

    stage "go rule (GM-736 CRE base int8 as the candidate)"
    M="$GM736_DATA/measure/$CRE_BASE"
    rc=0; "$PY" "$HERE/go_rule.py" --ga "$M/s6-report.json" --gb "$M/s6b-report.json" --arm "$CRE_BASE" --costs "$M/costs" \
        > "$S/go_rule.txt" 2>&1 || rc=$?
    [ "$rc" = 1 ] || { summary "go rule on GM-736 CRE base int8: exit $rc, expected 1 (NO-GO)"; false; }
    summary "go rule (expected NO-GO): $(tail -1 "$S/go_rule.txt")"
    summary "DRY DONE; uptime: $(uptime | sed 's/.*load/load/')"
    exit 0
fi

# ---------------------------------------------------------------------------- pre (S0)
if [ "$CMD" = pre ]; then
    L="$OUT/pre.log"; : > "$L"
    rm -f "$OUT/s0.json" "$OUT/s0-partial.json"
    stage "S0 snapshot"
    "$PY" "$G730/snapshots.py" verify cre >> "$L" 2>&1 || { summary "S0: snapshots.py verify cre failed (fetch cre first)"; false; }
    stage "S0 C-R1, C-0"
    devmrr "$OUT/devmrr-base.json" "$CRE_FP32_ONNX/model.onnx" "$CRE_BASE_INT8/model.onnx" >> "$L" 2>&1
    "$PY" - "$G730" "$EMB/gm703" "$CRE_FP32_ONNX" "$OUT/devmrr-base.json" "$OUT/s0-partial.json" "$CR1_TEXTS" \
        "$CR1_MAX_COS_DIST" "$CRE_BASE_INT8" "$OUT/devmrr-args" >> "$L" 2>&1 <<'PYEOF'
import json, sys
from pathlib import Path
import numpy as np
sys.path.insert(0, sys.argv[1])
sys.path.insert(0, sys.argv[2])
import export as X
import parity as P
import train_encoder as TE
fp32_dir, n, tol = Path(sys.argv[3]), int(sys.argv[6]), float(sys.argv[7])
a = TE.parse(["--model", "cre", "--stage", "final", "--lr", "1e-5", "--out", sys.argv[9]])
data = TE.Data(a)
texts = [t["structured"] for t in data.dev_nodes][:n]
queries = [r["text"] for r in P.load_sample() if r["bin"] == "query"]
tok = P.tokenizer(fp32_dir / "tokenizer.json", a.max_len_doc)
ids = [tok.encode(t).ids for t in texts + queries]
model = X.load_torch("cre")
ref = P.cls_vectors(P.session(fp32_dir / "model.onnx"), ids)
dist = [1.0 - float(np.dot(P.normalize(P.torch_hidden(model, i)[0]), r)) for i, r in zip(ids, ref)]
base = json.load(open(sys.argv[4]))
out = {"cr1": {"texts": len(texts), "queries": len(queries), "maxCosDist": max(dist), "tol": tol,
               "pass": max(dist) <= tol},
       "c0": {"mrr": base[str(fp32_dir / "model.onnx")], "devQueries": base["devQueries"], "onnx": str(fp32_dir)},
       "baseInt8": {"mrr": base[str(Path(sys.argv[8]) / "model.onnx")], "onnx": sys.argv[8]}}
Path(sys.argv[5]).write_text(json.dumps(out, indent=1) + "\n")
print(json.dumps(out))
PYEOF
    summary "S0 C-R1: max cosine distance $(jget "$OUT/s0-partial.json" cr1.maxCosDist) (<= $CR1_MAX_COS_DIST) -> $(jget "$OUT/s0-partial.json" cr1.pass); C-0 dev MRR $(jget "$OUT/s0-partial.json" c0.mrr); base int8 dev MRR $(jget "$OUT/s0-partial.json" baseInt8.mrr)"
    stage "S0 C-R2"
    Q="$OUT/cr2"; rm -rf "$Q"; mkdir -p "$Q/work"
    "$PY" - "$G730" "$Q/fp32" >> "$L" 2>&1 <<'PYEOF'
import json, sys
from pathlib import Path
sys.path.insert(0, sys.argv[1])
import export as X
out = Path(sys.argv[2])
files = X.export_dir(X.load_torch("cre"), "cre", out)
if not (out / "EXPORT.json").exists():
    (out / "EXPORT.json").write_text(json.dumps({"source": "gm737 S0 C-R2: export.export_dir of the unmodified cre",
                                                "model_onnx_sha256": files["model.onnx"]}, indent=1) + "\n")
print(json.dumps(files))
PYEOF
    rc=0
    recipe "$Q/models" "$Q/fp32" --export --alpha "$EDGE_ALPHA" >> "$L" 2>&1
    recipe "$Q/models" "$Q/fp32" --gate >> "$L" 2>&1 || rc=$?
    [ "$rc" = 0 ] || [ "$rc" = 3 ] || false
    "$PY" - "$OUT/s0-partial.json" "$Q/work/gate-s7.json" "$GM736_GATE_MEDIAN" "$CR2_TOL" "$OUT/s0.json" <<'PYEOF'
import json, sys
s0, gate = json.load(open(sys.argv[1])), json.load(open(sys.argv[2]))
med, want, tol = gate["Q-D"]["coderankembed"]["median"], float(sys.argv[3]), float(sys.argv[4])
s0["cr2"] = {"median": med, "want": want, "tol": tol, "gateOk": gate["ok"], "pass": abs(med - want) <= tol + 1e-12}
s0["pass"] = bool(s0["cr1"]["pass"] and s0["cr2"]["pass"])
json.dump(s0, open(sys.argv[5], "w"), indent=1)
PYEOF
    summary "S0 C-R2: gate median $(jget "$OUT/s0.json" cr2.median) vs GM-736 $GM736_GATE_MEDIAN +- $CR2_TOL -> $(jget "$OUT/s0.json" cr2.pass)"
    [ "$(jget "$OUT/s0.json" pass)" = True ] || { summary "STOP S0: a recipe control failed; no GPU job (diagnose first)"; false; }
    stage "S0 grid jobs"
    STG="$OUT/grid-staged"; rm -rf "$STG"
    for fam in $FAMILIES; do "$PY" "$G730/make_jobs.py" grid --route "$CRE_ROUTE" --family "$fam" --out-dir "$STG" >> "$L" 2>&1; done
    for f in "$STG"/*.toml; do
        cmp -s "$f" "$JOBS/$(basename "$f")" || { summary "grid TOML $(basename "$f") differs from the committed one"; false; }
    done
    GRID_TOMLS=()
    for f in "$STG"/*.toml; do GRID_TOMLS+=("$JOBS/$(basename "$f")"); done
    budget_each "$STG" "${GRID_TOMLS[@]}" \
        || { summary "budget of every grid TOML REFUSED:$BUDGET_REFUSED (see $STG/budget-*.txt)"; false; }
    summary "S0 pass; committed grid TOMLs ($FAMILIES) equal the generated ones; budget admits$BUDGET_OK; refused (do not launch):${BUDGET_REFUSED:- none}"
    exit 0
fi

# ---------------------------------------------------------------------------- freeze
if [ "$CMD" = freeze ]; then
    stage "freeze"
    [ "$(jget "$OUT/s0.json" pass)" = True ] || { summary "freeze: no passing $OUT/s0.json (run pre)"; false; }
    rc=0; "$PY" "$G730/freeze.py" --route cre --run "$RUN" --final "$FINAL" --base-mrr "$(jget "$OUT/s0.json" c0.mrr)" \
        > "$OUT/freeze.log" 2>&1 || rc=$?
    if [ "$rc" = 2 ]; then summary "freeze cre: STOP (S1 or S4; CRE-ft does not beat J on dev if S4): $(tr '\n' ';' < "$OUT/freeze.log")"; exit 0; fi
    [ "$rc" = 0 ]
    STG="$OUT/final-staged"; rm -rf "$STG"
    for fam in $FAMILIES; do
        "$PY" "$G730/make_jobs.py" final --route cre --final "$FINAL" --family "$fam" --out-dir "$STG" >> "$OUT/freeze.log" 2>&1
    done
    stage "freeze budget"
    install_jobs "$STG" "$OUT/freeze.log"
    summary "freeze cre: $(grep -E 'winner|S1' "$OUT/freeze.log" | tr '\n' ';'); final TOMLs installed ($FAMILIES)"
    exit 0
fi

# ---------------------------------------------------------------------------- quant (stage Q)
if [ "$CMD" = quant ]; then
    [ "$(jget "$OUT/s0.json" pass)" = True ] || { summary "quant: no passing $OUT/s0.json (run pre)"; false; }
    Q="$OUT/quant"; mkdir -p "$Q/work"
    FIN="$RUN/out/final/onnx-fp32"
    rm -f "$Q/recipe.json"
    if [ -z "$QAT_RUN" ]; then
        stage "C-P, Q0"
        for step in final shuffled; do
            [ "$(jget "$RUN/out/$step/export.json" cp.pass)" = True ] || { summary "cre $step: C-P failed on the instance"; false; }
        done
        summary "Q0 (instance, early signal): $(tr -d '\n ' < "$RUN/out/final/export.json" | grep -oE '"cp2":\{[^}]*\}' || echo 'no cp2')"

        stage "Q1"
        recipe "$Q/q1" "$FIN" --sweep "$Q1_ALPHAS" >> "$Q/quant.log" 2>&1
        cp "$Q/work/sweep-s7.json" "$Q/q1-sweep.json"
        read -r ALPHA MED <<< "$(best_of "$Q/q1-sweep.json")"
        rc=0; try_gate q1 "$Q/q1" "$FIN" "$ALPHA" || rc=$?
        if [ "$rc" = 0 ]; then passed q1 "$Q/q1" "$ALPHA"; fi
        [ "$rc" = 0 ] || [ "$rc" = 3 ] || false
        if [ "$rc" = 3 ] && "$PY" -c 'import sys; sys.exit(0 if float(sys.argv[1]) == float(sys.argv[2]) else 1)' "$ALPHA" "$EDGE_ALPHA"; then
            stage "Q1b"
            recipe "$Q/q1b" "$FIN" --sweep "$Q1B_ALPHAS" >> "$Q/quant.log" 2>&1
            cp "$Q/work/sweep-s7.json" "$Q/q1b-sweep.json"
            read -r A2 M2 <<< "$(best_of "$Q/q1b-sweep.json")"
            if "$PY" -c 'import sys; sys.exit(0 if float(sys.argv[1]) > float(sys.argv[2]) else 1)' "$M2" "$MED"; then
                ALPHA="$A2"; MED="$M2"
                rc=0; try_gate q1b "$Q/q1b" "$FIN" "$ALPHA" || rc=$?
                if [ "$rc" = 0 ]; then passed q1b "$Q/q1b" "$ALPHA"; fi
                [ "$rc" = 0 ] || [ "$rc" = 3 ] || false
            else
                summary "Q1b: best of $Q1B_ALPHAS (alpha $A2, median $M2) not above alpha $EDGE_ALPHA's $MED; no new gate"
            fi
        fi
        if [ "$rc" = 3 ]; then
            stage "Q2"
            recipe "$Q/q2" "$FIN" --sensitivity --alpha "$ALPHA" >> "$Q/quant.log" 2>&1
            grc=0; recipe "$Q/q2" "$FIN" --greedy --alpha "$ALPHA" >> "$Q/quant.log" 2>&1 || grc=$?
            [ "$grc" = 0 ] || [ "$grc" = 3 ] || false
            cp "$Q/work/exclude-s7.json" "$Q/q2-exclude.json"
            summary "Q2: R2 at alpha $ALPHA, greedy $( [ "$grc" = 0 ] && echo 'reached the selection target' || echo 'did not reach the selection target'), $(tr -d '\n ' < "$Q/q2-exclude.json")"
            rc=0; try_gate q2 "$Q/q2" "$FIN" "$ALPHA" "$Q/q2-exclude.json" || rc=$?
            if [ "$rc" = 0 ]; then passed q2 "$Q/q2" "$ALPHA" "$Q/q2-exclude.json"; fi
            [ "$rc" = 0 ] || [ "$rc" = 3 ] || false
        fi
        if [ "$rc" = 3 ] && [ -n "${GM737_NO_QAT:-}" ]; then
            summary "STOP Q1-Q2 missed: QAT is not supported for $GM737_NO_QAT (owner question); no QAT TOML staged"
            exit 3
        fi
        if [ "$rc" = 3 ]; then
            stage "QAT jobs"
            STG="$Q/qat-staged"; rm -rf "$STG"
            STEPS_ARG=()
            [ -z "$QAT_STEPS" ] || STEPS_ARG=(--steps "$QAT_STEPS")
            for fam in $FAMILIES; do
                "$PY" "$G730/make_jobs.py" qat --route "$CRE_ROUTE" --init-run "$RUN" ${STEPS_ARG[@]+"${STEPS_ARG[@]}"} --family "$fam" \
                    --out-dir "$STG" >> "$Q/quant.log" 2>&1
            done
            install_jobs "$STG" "$Q/quant.log"
            summary "Q1-Q2 missed: $CRE_ROUTE-qat TOMLs ($FAMILIES, ${QAT_STEPS:-make_jobs default} steps) installed; launch by rule, then quant --qat-run"
            exit 0
        fi
    else
        stage "Q3"
        # The QAT'd fp32 ($QFP) is calibrated and quantised; the int8 is compared with the
        # fine-tuned fp32 the QAT distilled to ($FIN) in the sweep, the selection, the gate and C-P2.
        QFP="$QAT_RUN/out/qat/onnx-fp32"
        recipe "$Q/q3" "$QFP" --ref-fp32-dir "$FIN" --sweep "$Q1_ALPHAS" >> "$Q/quant.log" 2>&1
        cp "$Q/work/sweep-s7.json" "$Q/q3-sweep.json"
        read -r ALPHA MED <<< "$(best_of "$Q/q3-sweep.json")"
        "$PYQ" -I - "$EMB/gm736" "$QFP" "$Q/q3-plain.json" "$FIN" <<'PYEOF' >> "$Q/quant.log" 2>&1
import argparse, json, sys, tempfile
from pathlib import Path
sys.path.insert(0, sys.argv[1])
import recipe as R
import smooth as S
fp32 = Path(sys.argv[2])
a = argparse.Namespace(fp32_dir=fp32, ref_fp32_dir=Path(sys.argv[4]), work=Path(sys.argv[3]).parent / "work",
                       calib=R.CALIB, select=R.SELECT, limit=None)
c = R.Ctx(a)
ids, ref = c.select()
with tempfile.TemporaryDirectory(prefix="gm737-plain-") as tmp:
    q = Path(tmp) / "int8.onnx"
    S.quantize(fp32 / "model.onnx", q, "s7")
    r = R.qd(q, ids, ref)
Path(sys.argv[3]).write_text(json.dumps({"recipe": "plain s7", **c.common(), **r}, indent=1) + "\n")
print(json.dumps(r))
PYEOF
        PMED="$(jget "$Q/q3-plain.json" median)"
        # the higher selection median is gated, once; a tie goes to R1
        if "$PY" -c 'import sys; sys.exit(0 if float(sys.argv[1]) > float(sys.argv[2]) else 1)' "$PMED" "$MED"; then
            Q3_HOW=plain
        else
            Q3_HOW="$ALPHA"
        fi
        summary "Q3 (reference: the fine-tuned fp32): R1 best alpha $ALPHA (selection median $MED); plain s7 selection median $PMED; gating $( [ "$Q3_HOW" = plain ] && echo 'plain s7' || echo "R1 at alpha $ALPHA")"
        rc=0; try_gate q3 "$Q/q3" "$QFP" "$Q3_HOW" "" "$FIN" || rc=$?
        [ "$rc" = 0 ] || [ "$rc" = 3 ] || false
        if [ "$rc" = 3 ]; then
            summary "STOP Q4: no int8 recipe for CRE-ft (Q1, Q1b, Q2, Q3 missed); GM-737 is a no-go"
            exit 0
        fi
        passed q3 "$Q/q3" "$Q3_HOW"
    fi

    stage "shuffled int8"
    EXCL="$("$PY" -c 'import json,sys; print(json.load(open(sys.argv[1]))["excludeFile"] or "")' "$Q/recipe.json")"
    ALPHA="$("$PY" -c 'import json,sys; a=json.load(open(sys.argv[1]))["alpha"]; print("plain" if a is None else a)' "$Q/recipe.json")"
    if [ "$ALPHA" = plain ]; then HOW=(--plain); else HOW=(--alpha "$ALPHA"); fi
    recipe "$Q/shuffled" "$RUN/out/shuffled/onnx-fp32" --export "${HOW[@]}" ${EXCL:+--exclude-file "$EXCL"} >> "$Q/quant.log" 2>&1
    summary "quant done: candidate $(jget "$Q/recipe.json" modelDir); shuffled $Q/shuffled/coderankembed-int8-sq-s7 ($( [ "$ALPHA" = plain ] && echo 'plain s7' || echo "alpha $ALPHA")${EXCL:+, $EXCL})"
    exit 0
fi

# ---------------------------------------------------------------------------- eval (stage B)
[ -x "$BIN" ] || { summary "no g-mesh binary at $BIN (cargo build --release -p g-mesh --features embed-eval)"; false; }
Q="$OUT/quant"
[ -f "$Q/recipe.json" ] || { summary "eval: no $Q/recipe.json (stage Q has not passed)"; false; }
[ -e "$V2/work" ] || ln -s "$EVAL_DATA/work" "$V2/work"
stage "references (M10)"
for arm in "$INT8" "$J_ARM" "$CRE_BASE" random shuffled; do
    for c in $V2_CORPORA; do
        [ -f "$V2_RUNS/$arm/$c/manifest.json" ] || { summary "M10: no v2 run $V2_RUNS/$arm/$c"; false; }
    done
done
stage "S5 dev"
"$PY" "$G730/eval_checks.py" s5 --result "$RUN/out/shuffled/result.json" > "$OUT/s5.txt" 2>&1 \
    || { summary "S5 dev (shuffled control) FAILED: invalid, no verdict: $(tr '\n' ' ' < "$OUT/s5.txt" | cut -c1-300)"; false; }
stage "register"
REG="$G730/register_arms.py"
{
    "$PY" "$REG" embed --name "$CAND" --base cre --src "$(jget "$Q/recipe.json" modelDir)" --role quality --words-shuffled
    "$PY" "$REG" embed --name "$SHUF" --base cre --src "$Q/shuffled/coderankembed-int8-sq-s7" --role informational
    "$PY" "$REG" embed --name "$FP32_ARM" --base cre --src "$RUN/out/final/onnx-fp32" --role informational
    "$PY" "$REG" verify
} >> "$OUT/eval.log" 2>&1
stage "v2 runs"
for arm in "$CAND" "$CAND-words-shuffled" "$SHUF" "$FP32_ARM"; do
    for c in $V2_CORPORA; do
        timed "$OUT/v2.log" nice -n 10 "$BIN" debug-embed-eval run --eval-dir "$V2" --variant "$arm" --corpus "$c" --out "$V2_RUNS"
    done
done
"$PY" "$REG" check-run --runs "$V2_RUNS" --names "$CAND,$CAND-words-shuffled,$SHUF,$FP32_ARM" >> "$OUT/eval.log" 2>&1
stage "C-S"
"$PY" "$G730/eval_checks.py" cs --runs "$V2_RUNS" --eval-dir "$V2" --arm "$SHUF" --base "$CRE_BASE" > "$OUT/cs.txt" 2>&1 \
    || { summary "S5/C-S (shuffled vs CRE base int8 on v2) FAILED: invalid, no verdict: $(tr '\n' ' ' < "$OUT/cs.txt" | cut -c1-300)"; false; }
stage "P3"
for c in $V2_CORPORA; do
    "$PYQ" -I "$EMB/gm703/parity.py" --rust-queries "$V2_RUNS/$CAND/$c" --model-dir "$(jget "$Q/recipe.json" modelDir)" \
        --eval-dir "$V2" --out "$OUT" --name "p3-$CAND-$c.json" --min-cosine 0 >> "$OUT/eval.log" 2>&1
done
stage "reports"
report() {  # report <name> <reference> <arm>...
    local name="$1" ref="$2"; shift 2
    local runs=()
    for arm in "$ref" "$@" random shuffled; do runs+=("$V2_RUNS/$arm"); done
    timed "$OUT/report-$name.log" "$BIN" debug-embed-eval report --eval-dir "$V2" --reference "$ref" --json "$OUT/report-$name.json" "${runs[@]}"
}
report ga "$INT8" "$CAND"
report gb "$J_ARM" "$CAND"
report cs "$CRE_BASE" "$SHUF"
report info "$CRE_BASE" "$CAND" "$FP32_ARM" "$CAND-words-shuffled"
summary "reports: G-A $(jget "$OUT/report-ga.json" "arms.$CAND.verdict"); G-B verdict (not read) $(jget "$OUT/report-gb.json" "arms.$CAND.verdict" | cut -c1-120)"
stage "costs"
timed "$OUT/costs.log" env GMESH_BIN="$BIN" REF="$INT8" VARIANTS="$CAND" EVAL_DIR="$V2" SKIP_QUALITY=1 CONTROLS="random shuffled" \
    RUNS="$V2_RUNS" OUT="$OUT/costs" bash "$EMB/measure_costs.sh"
timed "$OUT/report-costs.log" "$BIN" debug-embed-eval report --eval-dir "$V2" --reference "$INT8" --costs "$OUT/costs/costs.toml" \
    --json "$OUT/report-costs.json" "$V2_RUNS/$INT8" "$V2_RUNS/$CAND" "$V2_RUNS/random" "$V2_RUNS/shuffled"
timed "$OUT/report-set.log" "$PYQ" -I "$REPO/eval/training/gm436/report_gm436.py" --bin "$BIN" --runs "$V2_RUNS" \
    --eval-dir "$V2" --reference "$INT8" --arm "$INT8" --arm "$CAND" --out "$OUT/report-set"
stage "go rule"
rc=0
"$PY" "$HERE/go_rule.py" --ga "$OUT/report-ga.json" --gb "$OUT/report-gb.json" --arm "$CAND" --costs "$OUT/costs" \
    > "$OUT/go_rule.txt" 2>&1 || rc=$?
[ "$rc" = 0 ] || [ "$rc" = 1 ] || [ "$rc" = 4 ] || { summary "go rule exit $rc: $(tr '\n' ' ' < "$OUT/go_rule.txt")"; false; }
summary "go rule (exit $rc): $(tr '\n' ';' < "$OUT/go_rule.txt")"
summary "EVAL DONE; uptime: $(uptime | sed 's/.*load/load/')"
