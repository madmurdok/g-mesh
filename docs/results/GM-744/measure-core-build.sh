#!/usr/bin/env bash
# Core build baseline (GM-744): cold `cargo build -p g-mesh --lib --timings`, then
# incremental rebuilds after touching three module roots, REPEATS times each.
#
#   docs/results/GM-744/measure-core-build.sh [--dry-run] [--tiny] [repo-root]
#
# --dry-run  print the commands, run nothing
# --tiny     smoke test: the toolchain assert plus one touch+build of the tiny `wire` crate
# Env: REPEATS (default 3), OUT (default <repo>/docs/results/GM-744/run-<date>).
# Invariants: toolchain is 1.97.1 (the CI pin); sccache is off (a cache hit measures
# nothing); the target dir is <repo>/target-measure, removed before the cold build.
set -euo pipefail

DRY=0; TINY=0; ROOT=""
for a in "$@"; do
  case "$a" in
    --dry-run) DRY=1 ;;
    --tiny) TINY=1 ;;
    *) ROOT="$a" ;;
  esac
done
ROOT="${ROOT:-$(cd "$(dirname "$0")/../../.." && pwd)}"
REPEATS="${REPEATS:-3}"
OUT="${OUT:-$ROOT/docs/results/GM-744/run-$(date +%Y%m%d-%H%M%S)}"
export PATH="$HOME/.cargo/bin:$PATH" RUSTUP_TOOLCHAIN=1.97.1
export RUSTC_WRAPPER= CARGO_BUILD_RUSTC_WRAPPER=
export CARGO_TARGET_DIR="$ROOT/target-measure"
TOUCHES=(core/src/cli/mod.rs core/src/mcp/mod.rs core/src/storage/mod.rs)
PKG="-p g-mesh --lib"
if [ "$TINY" = 1 ]; then PKG="-p g-mesh-wire --lib"; TOUCHES=(wire/src/lib.rs); REPEATS=1; fi

cargo --version | grep -q 1.97.1 || { echo "cargo is not 1.97.1: $(cargo --version)" >&2; exit 1; }
[ "$DRY" = 1 ] || mkdir -p "$OUT"
cd "$ROOT"

TOTAL=$(( 1 + ${#TOUCHES[@]} * REPEATS ))
N=0
SUMMARY="$OUT/summary.tsv"
[ "$DRY" = 1 ] || printf 'stage\trepeat\treal_s\tuser_s\tsys_s\tload_before\n' > "$SUMMARY"

# run_build <stage> <repeat> <cargo args...>
run_build() {
  local stage="$1" rep="$2"; shift 2
  N=$((N+1))
  local load; load=$(uptime | sed 's/.*load averages*: //')
  if [ "$DRY" = 1 ]; then echo "[$N/$TOTAL] $stage #$rep: /usr/bin/time -p cargo $* (load $load)"; return; fi
  local tf="$OUT/time-$N.txt"
  /usr/bin/time -p -o "$tf" cargo "$@" > "$OUT/build-$N.log" 2>&1 || { echo "build failed, see $OUT/build-$N.log" >&2; exit 1; }
  local real user sys
  real=$(awk '$1=="real"{print $2}' "$tf"); user=$(awk '$1=="user"{print $2}' "$tf"); sys=$(awk '$1=="sys"{print $2}' "$tf")
  printf '%s\t%s\t%s\t%s\t%s\t%s\n' "$stage" "$rep" "$real" "$user" "$sys" "$load" >> "$SUMMARY"
  echo "[$N/$TOTAL] $stage #$rep: real ${real}s user ${user}s sys ${sys}s load $load"
}

if [ "$TINY" = 0 ]; then
  if [ "$DRY" = 1 ]; then echo "rm -rf $CARGO_TARGET_DIR"; else rm -rf "$CARGO_TARGET_DIR"; fi
  run_build cold 1 build $PKG --timings
  if [ "$DRY" = 0 ]; then
    t=$(ls -t "$CARGO_TARGET_DIR"/cargo-timings/cargo-timing-*.html | head -1)
    cp "$t" "$OUT/cold-timings.html"
    echo "timings html: $OUT/cold-timings.html ($(wc -c < "$OUT/cold-timings.html") bytes)"
  fi
else
  N=$((N+1)); [ "$DRY" = 1 ] || cargo build $PKG >&2   # warm the tiny crate
fi

for f in "${TOUCHES[@]}"; do
  for r in $(seq 1 "$REPEATS"); do
    if [ "$DRY" = 1 ]; then echo "touch $f"; else touch "$f"; fi
    run_build "touch:$f" "$r" build $PKG
  done
done

[ "$DRY" = 1 ] && exit 0
echo
echo "== summary ($SUMMARY) =="
awk -F'\t' 'NR==1{next} {k=$1; a[k]=a[k]" "$3; u[k]=u[k]" "$4} END{for(k in a) print k": real"a[k]"  user"u[k]}' "$SUMMARY"
column -t -s$'\t' "$SUMMARY"
