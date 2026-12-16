#!/usr/bin/env bash
# GM-738 laptop side (docs/design/GM-738-absent-negatives.md, sections 1, 3 and 4):
# one fail-fast background script per call. Run it with bash (not zsh):
#
#   bash eval/training/gm738/run_measure.sh --dry
#   bash eval/training/gm738/run_measure.sh data
#   bash eval/training/gm738/run_measure.sh jobs --m2 <false-absent count>/<rows checked>
#   bash eval/training/gm738/run_measure.sh freeze --run <pulled gm738-jabs-grid run dir>
#   bash eval/training/gm738/run_measure.sh eval --run <pulled gm738-jabs-final run dir>
#
# --dry: the CPU smoke. absent.py on a few rows of each split (select --limit,
#   candidates, judge --dry-run --stub-verdict, verdicts, guard, export
#   --allow-short) into $OUT/absent-dry; train_encoder.py (jina full, a tiny
#   zustand / ky subset) with that export at lambda 0 and lambda 2 --select
#   absent; a stub passing s0.json (0/60), make_jobs.py grid --route jabs refused
#   without --s0 (control), then for every GPU family with it; budget.py check of
#   the grid job (GM-738 ledger, month total) and its install into $OUT/jobs-installed
#   (S3: refused -> FAILED); freeze.py --route jabs on
#   a fake run made of the smoke results (S1 is expected to STOP); the matched
#   floors and stage A on the stored v2 runs of the base and J (J standing in
#   for J'): gm697_floor_refit.py --match-base-run (its self-match control must
#   pass), gm452_paired_bootstrap.py --floors d6, gm738_go_rule.py --stage-a-only.
# data: absent.py over both splits into $GM738_DATA/absent-v1 (judge --run is the
#   GM-456 blind CLI route; a stop resumes by rerunning `data`). export stops
#   (FAILED) when a split is short of its per-language count (M5).
# jobs: S0. --m2 K/N is the M2 sample check's false-absent count over the rows
#   checked; point K/N > 5% or Wilson upper > 10% -> FAILED, no job TOML.
#   Otherwise the grid TOMLs for every GPU family (make_jobs.py --s0 $OUT/s0.json:
#   route jabs refuses without a passing S0) into $OUT/jobs-staged, budget.py
#   check of the g5 one (S3; refused -> FAILED), and only then the copy into
#   eval/gpu/jobs.
# freeze: freeze.py --route jabs (S1 replica, section 2.4 selection, S4 dev gate;
#   a STOP ends the step with no final TOML), then the final TOMLs the same way:
#   staged, budget-checked (refused -> FAILED), then copied into eval/gpu/jobs.
# eval: C-P on both steps, S5 dev of the shuffled control, register the final and
#   shuffled int8 exports as arms, v2 runs, the matched floors of J' against the
#   base, stage A (J' vs J, D6 floors) and gm738_go_rule.py --stage-a-only
#   --final-result (SEL: the final epoch was chosen inside the MRR band; else VOID).
#   Stage B (L6 re-scoring, gm461) is run by hand after a stage A pass.
# Before each GPU job: python eval/training/gm730/budget.py check --job <toml> (the
# script checks once when it writes the TOMLs; the ledger moves with every run).
#
# Writes $OUT/progress.log and $OUT/summary.txt (one line per stage; FAILED on the
# first error). Environment: PY (the gm730 venv python), GMESH_BIN (default
# <worktree>/target/release/g-mesh, built with --features embed-eval),
# GM738_DATA, GM730_DATA, GM456_DATA, EVAL_DATA, GM738_OUT, THREADS.

# shellcheck disable=SC2086 # arm and corpus lists are space-separated strings
set -Eeuo pipefail

if [ -z "${GM738_CAFFEINATED:-}" ]; then
    GM738_CAFFEINATED=1 exec caffeinate -i -s bash "$0" "$@"
fi

CMD="${1:-}"; shift || true
RUN=""; M2=""
while [ $# -gt 0 ]; do
    case "$1" in
        --run) RUN="$2"; shift ;;
        --m2) M2="$2"; shift ;;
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
GM738_DATA="${GM738_DATA:-$GMESH_DATA/gm738}"
GM730_DATA="${GM730_DATA:-$GMESH_DATA/gm730}"
GM456_DATA="${GM456_DATA:-$GMESH_DATA/gm456}"
EVAL_DATA="${EVAL_DATA:-${GMESH_EVAL_DATA:-$HOME/Projects/ClaudeProjects/.data/g-mesh/g-mesh-eval-data}/v2}"  # default as in eval/gmesh_data.py
EVAL_DATA="${EVAL_DATA/#\~/$HOME}"  # a leading ~ expands as in Python
PY="${PY:-$GM730_DATA/venv-probe/bin/python}"
BIN="${GMESH_BIN:-$REPO/target/release/g-mesh}"
THREADS="${THREADS:-4}"
V2="$EMB/v2"
V2_RUNS="$EVAL_DATA/work/runs"
V2_CORPORA="excalidraw g-mesh gin py-requests ripgrep task-tracker-mcp"
INT8=jina-v2-base-code-int8-structured
J_ARM=gm730-jina-full-int8-structured
JP_ARM=gm738-jabs-int8-structured
JP_SHUF=gm738-jabs-shuf-int8-structured
FINAL="$GM738_DATA/final_configs.json"
JOBS="$REPO/eval/gpu/jobs"
ABSENT="$GM738_DATA/absent-v1"
FAMILIES="$("$PY" -c 'import sys; sys.path.insert(0, sys.argv[1]); import make_jobs; print(" ".join(make_jobs.FAMILIES))' "$G730")"
case "$CMD" in
    --dry) OUT="${GM738_OUT:-$GM738_DATA/dry}" ;;
    data|jobs|freeze|eval) OUT="${GM738_OUT:-$GM738_DATA/measure}" ;;
    *) echo "usage: run_measure.sh --dry | data | jobs --m2 K/N | freeze --run DIR | eval --run DIR" >&2; exit 2 ;;
esac
mkdir -p "$OUT"
PROGRESS="$OUT/progress.log"
SUMMARY="$OUT/summary.txt"
export GMESH_DATA GM738_DATA GM730_DATA GM456_DATA GM730_PROGRESS="$PROGRESS"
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
# absent <out dir> <split> [--limit N] [--stub]: absent.py select .. guard for one split
absent_split() {
    local out="$1" split="$2" lim="$3" stub="$4" lg="$5"
    "$PY" "$HERE/absent.py" select --split "$split" --out "$out" $lim >> "$lg" 2>&1
    "$PY" "$HERE/absent.py" candidates --split "$split" --out "$out" --bin "$BIN" --threads "$THREADS" >> "$lg" 2>&1
    if [ "$stub" = stub ]; then
        "$PY" "$HERE/absent.py" judge --split "$split" --out "$out" --dry-run --stub-verdict >> "$lg" 2>&1
    else
        "$PY" "$HERE/absent.py" judge --split "$split" --out "$out" --run --jobs 3 >> "$lg" 2>&1
    fi
    "$PY" "$HERE/absent.py" verdicts --split "$split" --out "$out" >> "$lg" 2>&1
    "$PY" "$HERE/absent.py" guard --split "$split" --out "$out" --threads "$THREADS" >> "$lg" 2>&1
}
# s0_check <K/N> <s0.json>: the S0 sample check (point <= 5%, Wilson upper <= 10%); exit 1 on STOP
s0_check() {
    "$PY" - "$1" "$2" <<'PYEOF'
import json, math, sys
k, n = (int(x) for x in sys.argv[1].split("/"))
z = 1.959963984540054
p = k / n
hi = (p + z * z / (2 * n) + z * math.sqrt(p * (1 - p) / n + z * z / (4 * n * n))) / (1 + z * z / n)
ok = p <= 0.05 and hi <= 0.10
json.dump({"falseAbsent": k, "checked": n, "point": p, "wilsonUpper": hi, "pass": ok}, open(sys.argv[2], "w"), indent=1)
print(f"S0: false-absent {k}/{n} = {p:.3f}, Wilson upper {hi:.3f} -> {'pass' if ok else 'STOP'}")
sys.exit(0 if ok else 1)
PYEOF
}
# install_jobs <staged dir> <g5 toml name> <log>: S3 budget check of the staged g5 TOML;
# refused -> FAILED with nothing installed; else copy every staged TOML into eval/gpu/jobs
install_jobs() {
    local stg="$1" name="$2" lg="$3" rc=0
    "$PY" "$G730/budget.py" check --job "$stg/$name" > "$stg/budget.txt" 2>&1 || rc=$?
    if [ "$rc" != 0 ]; then
        summary "budget (g5) of $name exit $rc, REFUSED: $(tr '\n' ';' < "$stg/budget.txt"); no TOML installed"
        false
    fi
    mkdir -p "$JOBS"
    cp "$stg"/*.toml "$JOBS/"
    echo "installed $(cd "$stg" && for f in ./*.toml; do printf '%s ' "$f"; done) into $JOBS" >> "$lg"
    summary "budget (g5) of $name ok: $(tr '\n' ';' < "$stg/budget.txt")"
}
# stage_a <J' arm> <label> [final result.json]: matched floors of J' vs the base, stage A
# J' vs J, go rule stage A (+ SEL when the final run's result.json is given)
stage_a() {
    local arm="$1" label="$2" final="${3:-}"
    "$PY" "$EMB/gm697_floor_refit.py" --run "$V2_RUNS/$INT8" --eval-dir "$V2" --match-base-run "$V2_RUNS/$INT8" \
        --floors-out "$OUT/floors_base_self.json" > "$OUT/floors_base_self.txt" 2>&1
    "$PY" "$EMB/gm697_floor_refit.py" --run "$V2_RUNS/$arm" --eval-dir "$V2" --match-base-run "$V2_RUNS/$INT8" \
        --floors-out "$OUT/floors_matched_$label.json" > "$OUT/floors_matched_$label.txt" 2>&1
    summary "matched floors ($label): $(grep '^control' "$OUT/floors_base_self.txt"); $(grep '^base FIT rates' "$OUT/floors_matched_$label.txt"); $(grep '^matched floors' "$OUT/floors_matched_$label.txt" | sed 's/of .*:/:/')"
    timed "$OUT/stage_a_$label.log" "$PY" "$EMB/gm452_paired_bootstrap.py" --base-run "$V2_RUNS/$J_ARM" --run "$V2_RUNS/$arm" \
        --eval-dir "$V2" --floors d6 --out "$OUT/stage_a_$label.json"
    local rc=0
    "$PY" "$EMB/gm738_go_rule.py" --stage-a "$OUT/stage_a_$label.json" --stage-a-only \
        ${final:+--final-result "$final"} > "$OUT/go_rule_$label.txt" 2>&1 || rc=$?
    [ "$rc" = 0 ] || [ "$rc" = 1 ] || [ "$rc" = 3 ] || { summary "go rule ($label) exit $rc"; false; }
    summary "stage A ($label, $arm vs $J_ARM): $(grep -E '^(stage A|final selection) (pass|FAIL|held|VOID)' "$OUT/go_rule_$label.txt" | tr '\n' ';'); $(tail -1 "$OUT/go_rule_$label.txt")"
}

summary "GM-738 $CMD $(date '+%F %T'); uptime: $(uptime | sed 's/.*load/load/')"
"$PY" -c 'import torch, transformers, numpy; assert torch.__version__.startswith("2.2.2") and transformers.__version__ == "4.48.3" and numpy.__version__ == "1.26.4"'
[ -x "$BIN" ] || { summary "no g-mesh binary at $BIN (cargo build --release -p g-mesh --features embed-eval)"; false; }

# ---------------------------------------------------------------------------- dry
if [ "$CMD" = "--dry" ]; then
    S="$OUT"
    rm -rf "$S/absent-dry" "$S"/jabs-* "$S"/jobs* "$S/fake-run" "$S/s0.json"
    L="$S/dry.log"; : > "$L"
    stage "absent"
    absent_split "$S/absent-dry" train "--limit 16" stub "$L"
    absent_split "$S/absent-dry" dev "--limit 8" stub "$L"
    "$PY" "$HERE/absent.py" export --out "$S/absent-dry" --allow-short >> "$L" 2>&1
    summary "absent: $(grep -E '^(candidates|verdicts|guard) ' "$L" | cut -c1-160 | tr '\n' ';')"

    stage "train"
    ENC=(--model jina --stage grid --epochs 2 --batch 8 --resamples 1000 --train-repos zustand --max-train-queries 24
         --dev-repos ky --max-dev-queries 16 --docs-per-query 4 --bf16 --mode full --lr 1e-5 --tau 0.05 --alpha 0
         --absent-dir "$S/absent-dry" --absent-per-step 4 --absent-docs 3 --threads "$THREADS")
    timed "$L" "$PY" "$G730/train_encoder.py" "${ENC[@]}" --absent-weight 0 --out "$S/jabs-l0"
    t0="$(times_of "$L")"
    timed "$L" "$PY" "$G730/train_encoder.py" "${ENC[@]}" --absent-weight 2 --select absent --out "$S/jabs-l2"
    summary "train l0: $("$PY" -c 'import json,sys; t=json.load(open(sys.argv[1])); print([(h["epoch"], round(h["mrr"],4), h.get("cwAbsent")) for h in t["history"]], t["absent"]["train"], "train /", t["absent"]["dev"], "dev absent rows")' "$S/jabs-l0/train.json"); $t0"
    summary "train l2: $("$PY" -c 'import json,sys; t=json.load(open(sys.argv[1])); print([(h["epoch"], round(h["mrr"],4), h.get("cwAbsent"), h.get("absLoss")) for h in t["history"]], "docs/step", t["meanDocsPerStep"])' "$S/jabs-l2/train.json"); $(times_of "$L")"

    stage "jobs"
    s0_check 0/60 "$S/s0.json" >> "$L" 2>&1
    rc=0; "$PY" "$G730/make_jobs.py" grid --route jabs --out-dir "$S/jobs-nos0" >> "$L" 2>&1 || rc=$?
    { [ "$rc" != 0 ] && grep -q '^STOP S0' "$L" && [ ! -e "$S/jobs-nos0/gm738-jabs-grid.toml" ]; } \
        || { summary "S0 control: make_jobs.py grid --route jabs without --s0 was not refused (exit $rc)"; false; }
    summary "S0 control: make_jobs.py jabs without --s0 refused (exit $rc); stub s0.json 0/60 passes"
    for fam in $FAMILIES; do "$PY" "$G730/make_jobs.py" grid --route jabs --s0 "$S/s0.json" --family "$fam" --out-dir "$S/jobs" >> "$L" 2>&1; done
    JOBS="$S/jobs-installed" install_jobs "$S/jobs" gm738-jabs-grid.toml "$L"
    "$PY" - "$G730" "$S/jabs-l0" "$S/jabs-l2" "$S/fake-run" <<'PYEOF'
import json, shutil, sys
from pathlib import Path
sys.path.insert(0, sys.argv[1])
import make_jobs as MJ
for name, args in MJ.grid("jabs"):
    src = Path(sys.argv[2] if name == "abs-l0" else sys.argv[3])
    d = Path(sys.argv[4]) / "out" / name
    d.mkdir(parents=True, exist_ok=True)
    r = json.loads((src / "result.json").read_text())
    (d / "result.json").write_text(json.dumps(dict(r, name=name, args=args)))
    shutil.copy(src / "train.json", d / "train.json")
PYEOF
    rc=0; "$PY" "$G730/freeze.py" --route jabs --run "$S/fake-run" --final "$S/jobs/final_configs.json" > "$S/freeze.txt" 2>&1 || rc=$?
    [ "$rc" = 0 ] || [ "$rc" = 2 ] || { summary "freeze jabs exit $rc: $(tail -3 "$S/freeze.txt" | tr '\n' ' ')"; false; }
    summary "freeze (smoke results, S1 expected to STOP): exit $rc; $(tr '\n' ';' < "$S/freeze.txt")"

    stage "stage A (J as J')"
    stage_a "$J_ARM" dry
    summary "DRY DONE; uptime: $(uptime | sed 's/.*load/load/')"
    exit 0
fi

# ---------------------------------------------------------------------------- data
if [ "$CMD" = data ]; then
    stage "data"
    L="$OUT/data.log"
    for split in train dev; do
        stage "data $split"
        absent_split "$ABSENT" "$split" "" judge "$L"
        summary "data $split: $(grep -E "^(select $split: |candidates $split|verdicts $split|guard $split)" "$L" | tail -4 | cut -c1-200 | tr '\n' ';')"
    done
    stage "export"
    "$PY" "$HERE/absent.py" export --out "$ABSENT" >> "$L" 2>&1
    summary "data: $(grep '^export: {' "$L" | tail -1 | cut -c1-300); manifest $ABSENT/manifest.json"
    exit 0
fi

# ---------------------------------------------------------------------------- jobs (S0)
if [ "$CMD" = jobs ]; then
    stage "S0"
    [ -n "$M2" ] || { summary "jobs: --m2 K/N (the M2 false-absent count) is required (S0)"; false; }
    rm -f "$OUT/s0.json"
    s0_check "$M2" "$OUT/s0.json" >> "$OUT/jobs.log" 2>&1
    summary "$(jget "$OUT/s0.json" point) point, $(jget "$OUT/s0.json" wilsonUpper) Wilson upper: S0 pass"
    stage "jobs"
    STG="$OUT/jobs-staged"; rm -rf "$STG"
    for fam in $FAMILIES; do
        "$PY" "$G730/make_jobs.py" grid --route jabs --s0 "$OUT/s0.json" --family "$fam" --out-dir "$STG" >> "$OUT/jobs.log" 2>&1
    done
    stage "jobs budget"
    install_jobs "$STG" gm738-jabs-grid.toml "$OUT/jobs.log"
    summary "jobs: grid TOMLs ($FAMILIES) installed in $JOBS"
    exit 0
fi

# ---------------------------------------------------------------------------- freeze
if [ "$CMD" = freeze ]; then
    stage "freeze"
    rc=0; "$PY" "$G730/freeze.py" --route jabs --run "$RUN" --final "$FINAL" > "$OUT/freeze.log" 2>&1 || rc=$?
    if [ "$rc" = 2 ]; then summary "freeze jabs: STOP (S1 or S4): $(tr '\n' ';' < "$OUT/freeze.log")"; exit 0; fi
    [ "$rc" = 0 ]
    STG="$OUT/final-staged"; rm -rf "$STG"
    for fam in $FAMILIES; do
        "$PY" "$G730/make_jobs.py" final --route jabs --final "$FINAL" --s0 "$OUT/s0.json" --family "$fam" \
            --out-dir "$STG" >> "$OUT/freeze.log" 2>&1
    done
    stage "freeze budget"
    install_jobs "$STG" gm738-jabs-final.toml "$OUT/freeze.log"
    summary "freeze jabs: $(grep -E 'winner|S1' "$OUT/freeze.log" | tr '\n' ';'); final TOMLs installed ($FAMILIES)"
    exit 0
fi

# ---------------------------------------------------------------------------- eval
stage "eval"
for step in final shuffled; do
    [ "$(jget "$RUN/out/$step/export.json" cp.pass)" = True ] || { summary "jabs $step: C-P failed on the instance"; false; }
done
"$PY" "$G730/eval_checks.py" s5 --result "$RUN/out/shuffled/result.json" > "$OUT/s5.txt" 2>&1 \
    || { summary "S5 dev (shuffled control) FAILED: $(tr '\n' ' ' < "$OUT/s5.txt" | cut -c1-300)"; false; }
REG="$G730/register_arms.py"
{
    "$PY" "$REG" embed --name "$JP_ARM" --base jina --src "$RUN/out/final/onnx-int8" --role quality
    "$PY" "$REG" embed --name "$JP_SHUF" --base jina --src "$RUN/out/shuffled/onnx-int8" --role informational
    "$PY" "$REG" verify
} >> "$OUT/eval.log" 2>&1
for arm in "$JP_ARM" "$JP_SHUF"; do
    for c in $V2_CORPORA; do
        nice -n 10 "$BIN" debug-embed-eval run --eval-dir "$V2" --variant "$arm" --corpus "$c" --out "$V2_RUNS" >> "$OUT/v2.log" 2>&1
    done
done
"$PY" "$REG" check-run --runs "$V2_RUNS" --names "$JP_ARM,$JP_SHUF" >> "$OUT/eval.log" 2>&1
"$PY" "$G730/eval_checks.py" cs --runs "$V2_RUNS" --eval-dir "$V2" --arm "$JP_SHUF" --base "$INT8" > "$OUT/cs.txt" 2>&1 \
    || { summary "S5/C-S (shuffled vs base on v2) FAILED: $(tr '\n' ' ' < "$OUT/cs.txt" | cut -c1-300)"; false; }
stage_a "$JP_ARM" final "$RUN/out/final/result.json"
summary "EVAL DONE (stage A above; stage B by hand after a pass); uptime: $(uptime | sed 's/.*load/load/')"
