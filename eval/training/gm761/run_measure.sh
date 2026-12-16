#!/usr/bin/env bash
# GM-761 round 2 laptop side (docs/design/GM-761-round2.md, sections 4-7 and 11): one
# fail-fast stage per call, each meant to run as one background script. Run it with bash:
#
#   bash eval/training/gm761/run_measure.sh pre
#   bash eval/training/gm761/run_measure.sh freeze --run <pulled gm761-cre2-grid run dir>
#   bash eval/training/gm761/run_measure.sh quant --run <pulled gm761-cre2-final run dir> [--qat-steps N]
#   bash eval/training/gm761/run_measure.sh quant --run <final run> --qat-run <pulled gm761-cre2-qat run dir>
#   bash eval/training/gm761/run_measure.sh runs --run <pulled gm761-cre2-final run dir>
#   bash eval/training/gm761/run_measure.sh ce
#   bash eval/training/gm761/run_measure.sh gate
#
# pre: S0 (no GPU spend on a failure). gm737/run_measure.sh pre with CRE_ROUTE=cre2 (snapshot
#   verify, C-R1, C-0 and the base int8 dev MRR by ORT, C-R2, the committed cre2 grid TOMLs equal
#   the generated ones, budget.py admits at least one family), then: C-0 within C0_WANT +- C0_TOL;
#   the names manifest (train_encoder's sha256 check, predicateSha256 = names.py's); C-0n and C-Fn,
#   the torch fp32 CPU dev name MRR (nameMrr, nameTop1) of base CRE and of CRE-ft (GM737_FINAL's
#   weights, params sha256 = its bestParamsSha256), with C-Fn < C-0n recorded, not gated (M5);
#   C-L: peft wraps the pinned NomicBert on the five targets with 60 LoRA pairs, a merged zero-step
#   model's CLS vectors equal the unwrapped model's (max cosine distance <= CL_TOL on CL_TEXTS dev
#   node texts), and one CPU step under grad checkpointing gives every lora_B a non-zero gradient
#   (every lora_A gradient is zero at step 0, since lora_B starts at zero). Writes $OUT/s0.json
#   (gm737's fields plus c0Check, names, c0n, cfn, cl; pass = all gates).
# freeze: freeze.py --route cre2 --base-mrr <C-0> --base-name-mrr <C-0n nameMrr> (S1, S4; a STOP
#   ends the stage with no final TOML: "no config keeps NL and recovers names on dev"), then the
#   final TOMLs for every family, each budget-checked; the admitted ones go to eval/gpu/jobs.
# quant: the Q chain of section 6, gm737/run_measure.sh quant with CRE_ROUTE=cre2 on this stage's
#   $OUT (Q1, Q1b, Q2, the cre2-qat TOMLs; with --qat-run Q3/Q4; the shuffled int8).
# runs: the candidate int8 ($OUT/quant/recipe.json modelDir) and the shuffled int8 registered as
#   v2 arms (register_arms.py; skipped when variants.toml already names them), verified, and their
#   v2 embedding runs on the six corpora, then check-run. No report and no metric (M2).
# ce: the CE scores the FIT gate reads: for (candidate, l6), (candidate, qat) and (shuffled, l6)
#   an APFS clone of the base cache (rerank_cache_gm761 for l6, rerank_cache_gm741_qat for qat)
#   unless the target cache exists, gm700_rust_pairs.py dump of the arm's K=30 windows, only the
#   pairs the clone's Rust arm lacks scored by the ignored Rust test
#   dump_logits_for_the_offline_eval (debug build), gm700_rust_pairs.py import.
# gate: gm761_d6_diag.py with arms J40 J20 F Fq B Fm N Nq S (seed 761, 10,000 resamples) on the
#   FIT half; exit 0 all gates pass, 3 go-only failure (D-G), 1 other failure, 2 a control stopped.
#
# Round 3 (docs/design/GM-761-round3.md sections 3, 4 and 6): ROUND=r3 (default r2: round 2 replays
# unchanged) runs on $GM761_DATA/measure-r3 with the r3 arm and cache names, and replaces pre/freeze by
#
#   ROUND=r3 bash eval/training/gm761/run_measure.sh soup
#   ROUND=r3 bash eval/training/gm761/run_measure.sh quant --run $GM761_DATA/measure-r3/soup-run
#
# soup: round 2's measure/s0.json copied into $OUT (quant needs a passing s0; sha256 in $OUT/s0.sha256),
#   then soup.py dev (lam grid SOUP_LAMS on F = GM737_FINAL and N = GM761_N_RUN), select (rule S-lam
#   against C-Fn of that s0.json, plus the lam-0.5 reproduction of probe P1; exit 2 = STOP: the soup
#   branch ends), mix of the chosen lam into $OUT/soup-run, cm (G0/C-M and G0/S-lam into $OUT/cm.json;
#   a failure stops the stage). The gate stage then passes the r3 caches, --misled-margin $MISLED_MARGIN
#   (Q1: 1.5 points) and --cm-json $OUT/cm.json to gm761_d6_diag.py. r3 quant has no QAT branch:
#   --qat-run/--qat-steps are refused, and a Q1-Q2 miss (gm737 with GM737_NO_QAT) or a missing
#   quant/recipe.json is "STOP quant", exit 3. r3's $OUT is GM761_R3_OUT (GM761_OUT is ignored) and
#   must not be round 2's dir.
#
# Fallback G (docs/design/GM-761-round3.md section 6): ROUND=r3g runs quant, runs, ce and gate on a
# pulled gm761-cre3-final run, on $GM761_R3G_OUT (default $GM761_DATA/measure-r3g; not round 2's or
# round 3's dir), with the gm761-cre3g-* arms and rerank_cache_gm761r3g_* caches. quant first copies
# round 2's s0.json (sha256 in $OUT/s0.sha256) and runs repro_dev.py: the final run's epoch-1 dev must
# reproduce the grid's (NL within 0.003, names within 0.010), else "STOP quant r3g", exit 2, no quant.
# Then the gm737 Q chain with CRE_ROUTE=cre3 (QAT only by the GM-737 rule: --qat-run/--qat-steps allowed).
# gate passes the r3g caches and --misled-margin $MISLED_MARGIN, no --cm-json (no soup, no C-M).
#   ROUND=r3g bash eval/training/gm761/run_measure.sh quant --run <pulled gm761-cre3-final run>
#
# Writes $OUT/progress.log and $OUT/summary.txt (one line per step; FAILED on the first error).
# Environment: PY (gm730 venv python), PYQ (GM-703 venv), GMESH_BIN, GMESH_DATA, GM761_DATA,
# GM761_NAMES (names.py output), GM737_FINAL (the pulled gm737-cre-final run, default the only
# $GMESH_DATA/gpu-runs/gm737-cre-final-*), GM730_DATA, GM456_DATA, EVAL_DATA, GM761_OUT, THREADS,
# QAT_STEPS; round 3: ROUND, GM761_N_RUN (default the only $GMESH_DATA/gpu-runs/gm761-cre2-final-*),
# GM761_R2_OUT (round 2's $OUT, default $GM761_DATA/measure), GM761_R3_OUT (default
# $GM761_DATA/measure-r3), SOUP_LAMS, MISLED_MARGIN.

set -Eeuo pipefail

if [ -z "${GM761_CAFFEINATED:-}" ]; then
    GM761_CAFFEINATED=1 exec caffeinate -i -s bash "$0" "$@"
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
G737="$REPO/eval/training/gm737"
EMB="$REPO/eval/embedding"
GMESH_DATA="${GMESH_DATA:-$HOME/Projects/ClaudeProjects/.data/g-mesh/g-mesh-data}"  # as in eval/gmesh_data.py
GMESH_DATA="${GMESH_DATA/#\~/$HOME}"
GM761_DATA="${GM761_DATA:-$GMESH_DATA/gm761}"
GM761_NAMES="${GM761_NAMES:-$GM761_DATA/names-v1}"
GM730_DATA="${GM730_DATA:-$GMESH_DATA/gm730}"
GM456_DATA="${GM456_DATA:-$GMESH_DATA/gm456}"
EVAL_DATA="${EVAL_DATA:-${GMESH_EVAL_DATA:-$HOME/Projects/ClaudeProjects/.data/g-mesh/g-mesh-eval-data}/v2}"  # default as in eval/gmesh_data.py
EVAL_DATA="${EVAL_DATA/#\~/$HOME}"  # a leading ~ expands as in Python
PY="${PY:-$GM730_DATA/venv-probe/bin/python}"
BIN="${GMESH_BIN:-$REPO/target/release/g-mesh}"
THREADS="${THREADS:-4}"
V2="$EMB/v2"
WORK="$EVAL_DATA/work"
V2_RUNS="$WORK/runs"
V2_CORPORA="excalidraw g-mesh gin py-requests ripgrep task-tracker-mcp"
ROUND="${ROUND:-r2}"
case "$ROUND" in
    r2) CAND=gm761-cre2-int8sq-structured
        SHUF=gm761-cre2-shuf-int8sq-structured
        L6_CACHE=rerank_cache_gm761r2_l6 QAT_CACHE=rerank_cache_gm761r2_qat SHUF_CACHE=rerank_cache_gm761r2_shuf_l6 ;;
    r3) CAND=gm761-cre3-int8sq-structured
        SHUF=gm761-cre3-shuf-int8sq-structured
        L6_CACHE=rerank_cache_gm761r3_l6 QAT_CACHE=rerank_cache_gm761r3_qat SHUF_CACHE=rerank_cache_gm761r3_shuf_l6 ;;
    r3g) CAND=gm761-cre3g-int8sq-structured
        SHUF=gm761-cre3g-shuf-int8sq-structured
        L6_CACHE=rerank_cache_gm761r3g_l6 QAT_CACHE=rerank_cache_gm761r3g_qat SHUF_CACHE=rerank_cache_gm761r3g_shuf_l6 ;;
    *) echo "ROUND must be r2 or r3, not $ROUND" >&2; exit 2 ;;
esac
SOUP_LAMS="${SOUP_LAMS:-0.5,0.6,0.7,0.8}"
P1_MRR=0.57035    # probe P1: NL dev MRR of the lam-0.5 soup (round-3 design, section 1)
P1_TOL=0.0005
MISLED_MARGIN="${MISLED_MARGIN:-1.5}"   # rule 3.5m margin m in points (owner Q1)
C0_WANT=0.45697   # GM-737's C-0 (laptop ORT dev MRR of the unmodified CRE), section 4
C0_TOL=0.001
CL_TEXTS=100
CL_TOL=1e-6
FINAL="$GM761_DATA/final_configs.json"
JOBS="$REPO/eval/gpu/jobs"
FAMILIES="$("$PY" -c 'import sys; sys.path.insert(0, sys.argv[1]); import make_jobs; print(" ".join(make_jobs.FAMILIES))' "$G730")"
case "$ROUND:$CMD" in
    r2:pre|r2:freeze|r2:quant|r2:runs|r2:ce|r2:gate) OUT="${GM761_OUT:-$GM761_DATA/measure}" ;;
    r3:soup|r3:quant|r3:runs|r3:ce|r3:gate) OUT="${GM761_R3_OUT:-$GM761_DATA/measure-r3}" ;;
    r3g:quant|r3g:runs|r3g:ce|r3g:gate) OUT="${GM761_R3G_OUT:-$GM761_DATA/measure-r3g}" ;;
    r3g:*) echo "usage: ROUND=r3g run_measure.sh quant --run DIR [--qat-steps N] [--qat-run DIR] | runs --run DIR | ce | gate" >&2; exit 2 ;;
    r3:*) echo "usage: ROUND=r3 run_measure.sh soup | quant --run DIR [--qat-steps N] [--qat-run DIR] | runs --run DIR | ce | gate" >&2; exit 2 ;;
    *) echo "usage: run_measure.sh pre | freeze --run DIR | quant --run DIR [--qat-steps N] [--qat-run DIR] | runs --run DIR | ce | gate" >&2; exit 2 ;;
esac
case "$CMD" in
    freeze|quant|runs) [ -n "$RUN" ] || { echo "$CMD needs --run <pulled run dir>" >&2; exit 2; } ;;
esac
if [ "$ROUND" = r3 ]; then
    R2_OUT="${GM761_R2_OUT:-$GM761_DATA/measure}"
    r3_real="$(cd "$OUT" 2>/dev/null && pwd -P || true)"; r2_real="$(cd "$R2_OUT" 2>/dev/null && pwd -P || true)"
    if [ "$OUT" = "$R2_OUT" ] || { [ -n "$r3_real" ] && [ "$r3_real" = "$r2_real" ]; }; then
        echo "ROUND=r3 output $OUT is round 2's dir; set GM761_R3_OUT to another dir" >&2; exit 2
    fi
    if [ "$CMD" = quant ] && { [ -n "$QAT_RUN" ] || [ -n "$QAT_STEPS" ]; }; then
        echo "ROUND=r3 quant: the soup run has no QAT branch (--qat-run/--qat-steps refused)" >&2; exit 2
    fi
fi
if [ "$ROUND" = r3g ]; then
    r3g_real="$(cd "$OUT" 2>/dev/null && pwd -P || true)"
    for other in "${GM761_R2_OUT:-$GM761_DATA/measure}" "${GM761_R3_OUT:-$GM761_DATA/measure-r3}"; do
        other_real="$(cd "$other" 2>/dev/null && pwd -P || true)"
        if [ "$OUT" = "$other" ] || { [ -n "$r3g_real" ] && [ "$r3g_real" = "$other_real" ]; }; then
            echo "ROUND=r3g output $OUT is another round's dir ($other); set GM761_R3G_OUT to another dir" >&2; exit 2
        fi
    done
fi
mkdir -p "$OUT"
PROGRESS="$OUT/progress.log"
SUMMARY="$OUT/summary.txt"
export GMESH_DATA GM761_DATA GM730_DATA GM456_DATA EVAL_DATA GM730_PROGRESS="$PROGRESS"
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
# gm737 <stage> [args]: gm737/run_measure.sh on this $OUT for route cre2
gm737() {
    GM737_CAFFEINATED=1 GM737_OUT="$OUT" CRE_ROUTE="$([ "$ROUND" = r3g ] && echo cre3 || echo cre2)" PY="$PY" bash "$G737/run_measure.sh" "$@"
}
# budget_each <out dir> <toml>...: budget.py check of each TOML; sets BUDGET_OK / BUDGET_REFUSED;
# returns 1 when none passes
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
# install_jobs <staged dir> <log>: only the budget-admitted TOMLs are copied into $JOBS; a refused
# one is removed from there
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
s0_pass() { [ -f "$OUT/s0.json" ] && [ "$(jget "$OUT/s0.json" pass)" = True ]; }
# only_run <var> <glob prefix>: prints $<var> if set, else the only $GMESH_DATA/gpu-runs/<prefix>* dir
only_run() {
    local runs
    if [ -n "${!1:-}" ]; then echo "${!1}"; return 0; fi
    shopt -s nullglob
    runs=("$GMESH_DATA"/gpu-runs/"$2"*)
    shopt -u nullglob
    [ "${#runs[@]}" = 1 ] || { summary "${#runs[@]} pulled $2* runs; set $1"; return 1; }
    echo "${runs[0]}"
}

summary "GM-761 $CMD $(date '+%F %T'); uptime: $(uptime | sed 's/.*load/load/')"

# ---------------------------------------------------------------------------- pre (S0)
if [ "$CMD" = pre ]; then
    L="$OUT/pre.log"; : > "$L"
    stage "S0 gm737 pre (C-R1, C-0, C-R2, cre2 grid TOMLs, budget)"
    gm737 pre
    stage "S0 names, C-0n, C-Fn, C-L"
    if [ -z "${GM737_FINAL:-}" ]; then
        shopt -s nullglob
        finals=("$GMESH_DATA"/gpu-runs/gm737-cre-final-*)
        shopt -u nullglob
        [ "${#finals[@]}" = 1 ] || { summary "S0: ${#finals[@]} pulled gm737-cre-final runs; set GM737_FINAL"; false; }
        GM737_FINAL="${finals[0]}"
    fi
    timed "$L" "$PY" - "$G730" "$HERE" "$GM761_NAMES" "$GM737_FINAL/out/final" "$OUT/s0-names.json" "$CL_TEXTS" \
        "$OUT/cl-args" "$THREADS" <<'PYEOF'
import contextlib, json, sys
from pathlib import Path
import numpy as np
sys.path.insert(0, sys.argv[1])
sys.path.insert(0, sys.argv[2])
import torch
import names as NM
import train_encoder as TE
import trainlib as L
names_dir, final, out, n_cl, scratch, threads = Path(sys.argv[3]), Path(sys.argv[4]), Path(sys.argv[5]), int(sys.argv[6]), sys.argv[7], sys.argv[8]
common = ["--model", "cre", "--stage", "grid", "--out", scratch, "--device", "cpu", "--threads", threads]
a = TE.parse(common + ["--lr", "1e-5", "--names-dir", str(names_dir)])
dev = L.setup_torch(a)
data = TE.Data(a)  # checks every names file against manifest.json's sha256
man = json.loads((names_dir / "manifest.json").read_text())
res = {"names": {"dir": str(names_dir), "manifestSha256": data.names_info["manifestSha256"],
                 "train": data.names_info["train"], "dev": data.names_info["dev"],
                 "predicateSha256": man.get("predicateSha256"), "predicateNow": NM.predicate_sha256()}}
res["names"]["pass"] = res["names"]["predicateSha256"] == res["names"]["predicateNow"] and data.names_info["dev"] > 0
snap = L.S.path_of(TE.MODELS["cre"][1])
toks = (L.tokenizer(snap, a.max_len_query), L.tokenizer(snap, a.max_len_doc))


def dev_names(model):
    ev, _, nm = TE.dev_eval_all(model, toks, data, dev, a, names=True)
    return dict(nm, mrr=L.summarize(ev)["mrr"])


base = TE.load_model("cre", a, dev)
res["c0n"] = dev_names(base)
print("C-0n", json.dumps(res["c0n"]), flush=True)
from safetensors.torch import load_file
sd = load_file(str(final / "weights" / "model.safetensors"))
want = json.loads((final / "train.json").read_text())["bestParamsSha256"]
got = L.params_sha256(sd)
if got != want:
    sys.exit(f"{final}/weights: params sha256 {got} != train.json bestParamsSha256 {want}")
ft = TE.load_model("cre", a, dev)
L.load_trainable(ft, sd)
res["cfn"] = dict(dev_names(ft), run=str(final.parent.parent), paramsSha256=got)
res["cfn"]["belowC0n"] = res["cfn"]["nameMrr"] < res["c0n"]["nameMrr"]
print("C-Fn", json.dumps(res["cfn"]), flush=True)
del ft

# C-L
la = TE.parse(common + ["--lr", "2e-4", "--mode", "lora", "--rank", "16", "--lora-targets", ",".join(TE.CRE_LORA_TARGETS)])
wrapped = TE.load_model("cre", la, dev)
names_a = [n for n, _ in wrapped.named_parameters() if "lora_A" in n]
kinds = sorted({n.split(".lora_A")[0].rsplit(".", 1)[-1] for n in names_a})
TE.grad_checkpoint(wrapped)
wrapped.train()
f = TE.embed_fn(wrapped, contextlib.nullcontext(), "cls")
qs = [q["text"] for q in data.dev_q[:8]]
ds = [data.texts[q["positives"][0]] for q in data.dev_q[:8]]
qv = L.forward_sorted(f, toks[0].encode_batch(qs), 8, L.pad_id(toks[0]), dev)
dv = L.forward_sorted(f, toks[1].encode_batch(ds), 8, L.pad_id(toks[1]), dev)
loss = torch.nn.functional.cross_entropy(qv @ dv.T / 0.05, torch.arange(len(qs)))
loss.backward()
gb = {n: float(p.grad.abs().sum()) if p.grad is not None else 0.0 for n, p in wrapped.named_parameters() if "lora_B" in n}
ga = {n: float(p.grad.abs().sum()) if p.grad is not None else 0.0 for n, p in wrapped.named_parameters() if "lora_A" in n}
fresh = TE.load_model("cre", la, dev).merge_and_unload()
base.eval()
fresh.eval()
texts = [t["structured"] for t in data.dev_nodes][:n_cl]
v0 = TE.embed_all(TE.embed_fn(base, contextlib.nullcontext(), "cls"), toks[1], texts, 32, dev)
v1 = TE.embed_all(TE.embed_fn(fresh, contextlib.nullcontext(), "cls"), toks[1], texts, 32, dev)
dist = float((1.0 - (v0 * v1).sum(1)).max())
res["cl"] = {"pairs": len(names_a), "kinds": kinds, "mergedMaxCosDist": dist, "texts": len(texts),
             "loraBNonZero": sum(v > 0 for v in gb.values()), "loraB": len(gb),
             "loraANonZero": sum(v > 0 for v in ga.values()), "loss": float(loss)}
res["cl"]["pass"] = (len(names_a) == 60 and kinds == sorted(TE.CRE_LORA_TARGETS) and len(gb) == 60
                     and res["cl"]["loraBNonZero"] == 60)
out.write_text(json.dumps(res, indent=1) + "\n")
print(json.dumps(res["cl"]))
PYEOF
    "$PY" - "$OUT/s0.json" "$OUT/s0-names.json" "$C0_WANT" "$C0_TOL" "$CL_TOL" <<'PYEOF'
import json, sys
s0, nm = json.load(open(sys.argv[1])), json.load(open(sys.argv[2]))
want, tol, cl_tol = float(sys.argv[3]), float(sys.argv[4]), float(sys.argv[5])
s0["gm737Pass"] = s0["pass"]
s0["c0Check"] = {"mrr": s0["c0"]["mrr"], "want": want, "tol": tol, "pass": abs(s0["c0"]["mrr"] - want) <= tol + 1e-12}
nm["cl"]["mergedTol"] = cl_tol
nm["cl"]["mergedPass"] = nm["cl"]["mergedMaxCosDist"] <= cl_tol
nm["cl"]["pass"] = bool(nm["cl"]["pass"] and nm["cl"]["mergedPass"])
s0.update(names=nm["names"], c0n=nm["c0n"], cfn=nm["cfn"], cl=nm["cl"])
s0["pass"] = bool(s0["gm737Pass"] and s0["c0Check"]["pass"] and nm["names"]["pass"] and nm["cl"]["pass"])
json.dump(s0, open(sys.argv[1], "w"), indent=1)
PYEOF
    summary "S0 C-0 $(jget "$OUT/s0.json" c0Check.mrr) vs $C0_WANT +- $C0_TOL -> $(jget "$OUT/s0.json" c0Check.pass); names $(jget "$OUT/s0.json" names.train) train / $(jget "$OUT/s0.json" names.dev) dev, predicate sha -> $(jget "$OUT/s0.json" names.pass)"
    summary "S0 C-0n name MRR $(jget "$OUT/s0.json" c0n.nameMrr) top-1 $(jget "$OUT/s0.json" c0n.nameTop1) (NL torch $(jget "$OUT/s0.json" c0n.mrr)); C-Fn name MRR $(jget "$OUT/s0.json" cfn.nameMrr) top-1 $(jget "$OUT/s0.json" cfn.nameTop1) (NL $(jget "$OUT/s0.json" cfn.mrr)); C-Fn < C-0n: $(jget "$OUT/s0.json" cfn.belowC0n) (M5, informational)"
    summary "S0 C-L: $(jget "$OUT/s0.json" cl.pairs) pairs on $(jget "$OUT/s0.json" cl.kinds); lora_B grads non-zero $(jget "$OUT/s0.json" cl.loraBNonZero)/$(jget "$OUT/s0.json" cl.loraB); merged max cos dist $(jget "$OUT/s0.json" cl.mergedMaxCosDist) (<= $CL_TOL) -> $(jget "$OUT/s0.json" cl.pass); $(times_of "$L")"
    s0_pass || { summary "STOP S0: a check failed; no GPU job (see $OUT/s0.json)"; false; }
    summary "S0 pass; --base-mrr $(jget "$OUT/s0.json" c0.mrr) --base-name-mrr $(jget "$OUT/s0.json" c0n.nameMrr); uptime: $(uptime | sed 's/.*load/load/')"
    exit 0
fi

# ---------------------------------------------------------------------------- soup (round 3)
if [ "$CMD" = soup ]; then
    L="$OUT/soup.log"; : > "$L"
    SD="$OUT/soup"; mkdir -p "$SD"
    stage "soup s0 copy"
    R2S0="$R2_OUT/s0.json"
    [ -f "$R2S0" ] && [ "$(jget "$R2S0" pass)" = True ] || { summary "soup: no passing round-2 $R2S0"; false; }
    cp "$R2S0" "$OUT/s0.json"
    S0SHA="$(shasum -a 256 "$OUT/s0.json" | cut -d' ' -f1)"
    echo "$S0SHA  $R2S0" > "$OUT/s0.sha256"
    FMRR="$(jget "$OUT/s0.json" cfn.mrr)"; FNAME="$(jget "$OUT/s0.json" cfn.nameMrr)"
    summary "soup: s0.json from $R2S0 (sha256 $S0SHA); C-Fn NL $FMRR, name MRR $FNAME"
    F_RUN="$(only_run GM737_FINAL gm737-cre-final-)"
    N_RUN="$(only_run GM761_N_RUN gm761-cre2-final-)"
    SRC=(--f-run "$F_RUN" --n-run "$N_RUN" --names-dir "$GM761_NAMES" --threads "$THREADS" --scratch "$SD/scratch")
    stage "soup dev"
    timed "$L" "$PY" "$HERE/soup.py" dev "${SRC[@]}" --lams "$SOUP_LAMS" --out "$SD/soup_dev.json"
    summary "soup dev (F $F_RUN, N $N_RUN): $("$PY" -c 'import json,sys; d=json.load(open(sys.argv[1]))["lams"]
print("; ".join("lam %s: NL %.5f names %.4f" % (k, v["mrr"], v["nameMrr"]) for k, v in d.items()))' "$SD/soup_dev.json"); $(times_of "$L")"
    stage "soup select"
    rc=0; "$PY" "$HERE/soup.py" select "$SD/soup_dev.json" --f-mrr "$FMRR" --f-name-mrr "$FNAME" --out "$SD/soup_select.json" \
        --repro-lam 0.5 --repro-mrr "$P1_MRR" --repro-tol "$P1_TOL" >> "$L" 2>&1 || rc=$?
    [ "$rc" = 0 ] || [ "$rc" = 2 ] || false
    REPRO="$(jget "$SD/soup_select.json" repro.pass)"; LAM="$(jget "$SD/soup_select.json" chosen)"
    summary "soup select (S-lam: NL >= $FMRR, name MRR > $FNAME): lam $LAM; lam-0.5 NL $(jget "$SD/soup_select.json" repro.mrr) vs P1 $P1_MRR +- $P1_TOL -> $REPRO"
    if [ "$REPRO" != True ]; then summary "STOP soup: lam 0.5 does not reproduce P1"; exit 2; fi
    if [ "$rc" = 2 ]; then summary "STOP soup: no eligible lam; the soup branch ends (fallback G)"; exit 2; fi
    stage "soup mix lam $LAM"
    timed "$L" "$PY" "$HERE/soup.py" mix "${SRC[@]}" --lam "$LAM" --out "$OUT/soup-run"
    summary "soup mix lam $LAM -> $OUT/soup-run: C-P final $(jget "$OUT/soup-run/out/final/export.json" cp.pass), shuffled $(jget "$OUT/soup-run/out/shuffled/export.json" cp.pass); shuffled sources equal base: F $(jget "$OUT/soup-run/out/shuffled/export.json" soup.FEqualsBase), N $(jget "$OUT/soup-run/out/shuffled/export.json" soup.NEqualsBase); $(times_of "$L")"
    stage "soup cm"
    timed "$L" "$PY" "$HERE/soup.py" cm "${SRC[@]}" --run "$OUT/soup-run" --select "$SD/soup_select.json" --out "$OUT/cm.json"
    summary "soup C-M $(jget "$OUT/cm.json" cm.pass) (onnx max cos dist $(jget "$OUT/cm.json" cm.onnxMaxCosDist)); S-lam $(jget "$OUT/cm.json" slam.pass) (torch $(jget "$OUT/cm.json" slam.devMrr) vs ORT $(jget "$OUT/cm.json" slam.ortMrr)); $(times_of "$L")"
    [ "$(jget "$OUT/cm.json" pass)" = True ] || { summary "STOP soup: C-M or S-lam failed (see $OUT/cm.json)"; false; }
    summary "soup done: quant --run $OUT/soup-run next; uptime: $(uptime | sed 's/.*load/load/')"
    exit 0
fi

# ---------------------------------------------------------------------------- freeze
if [ "$CMD" = freeze ]; then
    stage "freeze"
    s0_pass || { summary "freeze: no passing $OUT/s0.json (run pre)"; false; }
    rc=0; "$PY" "$G730/freeze.py" --route cre2 --run "$RUN" --final "$FINAL" --base-mrr "$(jget "$OUT/s0.json" c0.mrr)" \
        --base-name-mrr "$(jget "$OUT/s0.json" c0n.nameMrr)" > "$OUT/freeze.log" 2>&1 || rc=$?
    if [ "$rc" = 2 ]; then
        summary "freeze cre2: STOP (S1, or S4: no config keeps NL and recovers names on dev): $(tr '\n' ';' < "$OUT/freeze.log")"
        exit 0
    fi
    [ "$rc" = 0 ]
    STG="$OUT/final-staged"; rm -rf "$STG"
    for fam in $FAMILIES; do
        "$PY" "$G730/make_jobs.py" final --route cre2 --final "$FINAL" --family "$fam" --out-dir "$STG" >> "$OUT/freeze.log" 2>&1
    done
    stage "freeze budget"
    install_jobs "$STG" "$OUT/freeze.log"
    summary "freeze cre2: $(grep -E 'winner|S1' "$OUT/freeze.log" | tr '\n' ';'); final TOMLs installed ($FAMILIES)"
    exit 0
fi

# ---------------------------------------------------------------------------- quant (Q chain)
if [ "$CMD" = quant ]; then
    stage "quant (gm737 Q chain, route cre2)"
    [ "$ROUND" = r3g ] || s0_pass || { summary "quant: no passing $OUT/s0.json (run pre)"; false; }
    args=(quant --run "$RUN")
    [ -z "$QAT_RUN" ] || args+=(--qat-run "$QAT_RUN")
    [ -z "$QAT_STEPS" ] || args+=(--qat-steps "$QAT_STEPS")
    if [ "$ROUND" = r3g ]; then
        stage "quant r3g s0 copy"
        R2S0="${GM761_R2_OUT:-$GM761_DATA/measure}/s0.json"
        [ -f "$R2S0" ] && [ "$(jget "$R2S0" pass)" = True ] || { summary "quant r3g: no passing round-2 $R2S0"; false; }
        cp "$R2S0" "$OUT/s0.json"
        shasum -a 256 "$OUT/s0.json" | cut -d' ' -f1 > "$OUT/s0.sha256"
        summary "quant r3g: s0.json from $R2S0 (sha256 $(cat "$OUT/s0.sha256"))"
        stage "quant r3g dev reproduce"
        rc=0; "$PY" "$HERE/repro_dev.py" --run "$RUN" --final "$HERE/final_configs_cre3.json" --route cre3 \
            --out "$OUT/repro_dev.json" > "$OUT/repro_dev.log" 2>&1 || rc=$?
        summary "quant r3g dev reproduce: $(tr '\n' ' ' < "$OUT/repro_dev.log")"
        if [ "$rc" != 0 ]; then summary "STOP quant r3g: the final run's dev does not reproduce the grid's (exit $rc); no quant"; exit 2; fi
        stage "quant (gm737 Q chain, route cre3)"
    fi
    if [ "$ROUND" != r3 ]; then
        gm737 "${args[@]}"
        exit 0
    fi
    rc=0; GM737_NO_QAT="the soup run $RUN" gm737 "${args[@]}" || rc=$?
    if [ "$rc" = 3 ]; then
        summary "STOP quant: Q1, Q1b and Q2 missed on the soup run; QAT is not supported for a soup (owner question)"
        exit 3
    fi
    [ "$rc" = 0 ] || { summary "quant: gm737 quant exit $rc"; false; }
    [ -f "$OUT/quant/recipe.json" ] || { summary "STOP quant: no $OUT/quant/recipe.json after gm737 quant on the soup run"; exit 3; }
    exit 0
fi

# ---------------------------------------------------------------------------- runs (v2 embedding runs)
Q="$OUT/quant"
if [ "$CMD" = runs ]; then
    [ -x "$BIN" ] || { summary "no g-mesh binary at $BIN (cargo build --release -p g-mesh --features embed-eval)"; false; }
    [ -f "$Q/recipe.json" ] || { summary "runs: no $Q/recipe.json (the Q chain has not passed)"; false; }
    [ -e "$V2/work" ] || ln -s "$WORK" "$V2/work"
    stage "register"
    REG="$G730/register_arms.py"
    reg() {  # reg <arm> <src> <role>: register unless variants.toml already names the arm
        if grep -q "\"$1\"" "$V2/variants.toml"; then log "register: $1 already in variants.toml"; return 0; fi
        "$PY" "$REG" embed --name "$1" --base cre --src "$2" --role "$3"
    }
    {
        reg "$CAND" "$(jget "$Q/recipe.json" modelDir)" quality
        reg "$SHUF" "$Q/shuffled/coderankembed-int8-sq-s7" informational
        "$PY" "$REG" verify --names "$CAND,$SHUF"
    } >> "$OUT/runs.log" 2>&1
    stage "v2 runs"
    for arm in "$CAND" "$SHUF"; do
        for c in $V2_CORPORA; do
            timed "$OUT/v2.log" nice -n 10 "$BIN" debug-embed-eval run --eval-dir "$V2" --variant "$arm" --corpus "$c" --out "$V2_RUNS"
        done
    done
    "$PY" "$REG" check-run --runs "$V2_RUNS" --names "$CAND,$SHUF" >> "$OUT/runs.log" 2>&1
    summary "runs: $CAND and $SHUF on $V2_CORPORA ($(grep -c '^real ' "$OUT/v2.log") runs; last $(times_of "$OUT/v2.log")); uptime: $(uptime | sed 's/.*load/load/')"
    exit 0
fi

# ---------------------------------------------------------------------------- ce (Rust CE scores)
if [ "$CMD" = ce ]; then
    for arm in "$CAND" "$SHUF"; do
        [ -f "$V2_RUNS/$arm/gin/manifest.json" ] || { summary "ce: no v2 run of $arm (run the runs stage)"; false; }
    done
    stage "ce build"
    timed "$OUT/ce-build.log" cargo test --manifest-path "$REPO/Cargo.toml" -p g-mesh --lib --no-run
    # score <arm> <ce> <cache dir> <base cache>
    score() {
        local arm="$1" ce="$2" cache="$WORK/$3" base="$WORK/$4" d="$OUT/ce/$1-$2" model
        stage "ce $arm $ce"
        [ -d "$cache" ] || cp -c -R "$base" "$cache"
        rm -rf "$d"; mkdir -p "$d"
        "$PY" "$EMB/gm700_rust_pairs.py" dump --work "$WORK" --out "$d" --ce "$ce" --st-runs "runs/$arm" >> "$d/ce.log" 2>&1
        # keep only the pairs the cache's Rust arm has not scored
        "$PY" - "$EMB" "$WORK" "$d" "$cache" "$ce" "runs/$arm" >> "$d/ce.log" 2>&1 <<'PYEOF'
import argparse, json, sys
from pathlib import Path
sys.path.insert(0, sys.argv[1])
import gm700_rust_pairs as P
a = argparse.Namespace(work=Path(sys.argv[2]), ce=sys.argv[5], st_runs=sys.argv[6])
d, cache = Path(sys.argv[3]), Path(sys.argv[4])
cs, _ = P.setup(a)
py_arm, rust_arm = P.arms(a)
rs = P.B.open_cache(cache, cs, a.work, rust_arm, P.B.file_shas(a.work, py_arm))
keys = json.loads((d / "keys.json").read_text())
pairs = (d / "pairs.jsonl").read_text().splitlines()
keep = [i for i, (cn, q, h) in enumerate(keys) if rs.d[cn].get(q, {}).get(h) is None]
(d / "pairs.all.jsonl").write_text("\n".join(pairs) + "\n")
(d / "keys.json").write_text(json.dumps([keys[i] for i in keep]))
(d / "pairs.jsonl").write_text("".join(pairs[i] + "\n" for i in keep))
print(json.dumps({"pairs": len(keys), "new": len(keep)}))
PYEOF
        if [ -s "$d/pairs.jsonl" ]; then
            model="$WORK/models/$("$PY" -c 'import sys; sys.path.insert(0, sys.argv[1]); import rerank_eval as R
print(R.CE_DIR[R.SHIPPED_CE[sys.argv[2]]["py"]])' "$EMB" "$ce")"
            timed "$d/rust.log" env G_MESH_RERANK_MODEL="$ce" G_MESH_RERANK_MODEL_DIR="$model" RERANK_DUMP_IN="$d/pairs.jsonl" \
                RERANK_DUMP_OUT="$d/logits.jsonl" cargo test --manifest-path "$REPO/Cargo.toml" -p g-mesh --lib -- --ignored \
                dump_logits_for_the_offline_eval
            grep -q "test result: ok. 1 passed" "$d/rust.log" || { summary "ce $arm $ce: the dump test did not run once (see $d/rust.log)"; false; }
            "$PY" "$EMB/gm700_rust_pairs.py" import --work "$WORK" --dir "$d" --cache-dir "$cache" --ce "$ce" \
                --st-runs "runs/$arm" >> "$d/ce.log" 2>&1
        fi
        summary "ce $arm $ce -> $cache: $(grep -E '^\{"pairs"' "$d/ce.log" | tail -1); rust $( [ -f "$d/rust.log" ] && times_of "$d/rust.log" || echo 'none needed')"
    }
    score "$CAND" l6 "$L6_CACHE" rerank_cache_gm761
    score "$CAND" qat "$QAT_CACHE" rerank_cache_gm741_qat
    score "$SHUF" l6 "$SHUF_CACHE" rerank_cache_gm761
    summary "CE DONE; uptime: $(uptime | sed 's/.*load/load/')"
    exit 0
fi

# ---------------------------------------------------------------------------- gate (FIT gates G0-G4)
stage "gate"
for c in "$L6_CACHE" "$QAT_CACHE" "$SHUF_CACHE"; do
    [ -d "$WORK/$c" ] || { summary "gate: no $WORK/$c (run the ce stage)"; false; }
done
G="$OUT/gate"; mkdir -p "$G"
R3_ARGS=()
if [ "$ROUND" = r3g ]; then
    R3_ARGS=(--cand-l6-cache-dir "$WORK/$L6_CACHE" --cand-qat-cache-dir "$WORK/$QAT_CACHE" --shuf-l6-cache-dir "$WORK/$SHUF_CACHE"
             --misled-margin "$MISLED_MARGIN")
fi
if [ "$ROUND" = r3 ]; then
    R3_ARGS=(--cand-l6-cache-dir "$WORK/$L6_CACHE" --cand-qat-cache-dir "$WORK/$QAT_CACHE" --shuf-l6-cache-dir "$WORK/$SHUF_CACHE"
             --misled-margin "$MISLED_MARGIN" --cm-json "$OUT/cm.json")
fi
rc=0
timed "$G/diag.log" "$PY" "$EMB/gm761_d6_diag.py" --work "$WORK" --out-dir "$G" --arms J40,J20,F,Fq,B,Fm,N,Nq,S \
    --cand-run "runs/$CAND" --shuf-run "runs/$SHUF" ${R3_ARGS[@]+"${R3_ARGS[@]}"} || rc=$?
case "$rc" in
    0) verdict="all FIT gates pass: TEST run (section 8)" ;;
    3) verdict="only go cells fail: D-G (Go specialist, separate design); no TEST run" ;;
    1) verdict="a FIT gate fails: report, owner question; no TEST run" ;;
    2) verdict="a control stopped the run: no verdict" ;;
    *) summary "gate: gm761_d6_diag.py exit $rc (see $G/diag.log)"; false ;;
esac
summary "gate (exit $rc): $verdict; $G/round_gate.json; $(times_of "$G/diag.log"); uptime: $(uptime | sed 's/.*load/load/')"
[ "$rc" != 2 ] || exit 2
exit 0
